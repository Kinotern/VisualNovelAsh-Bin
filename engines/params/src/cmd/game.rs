//! 游戏目录上下文：按需读取 params.dat、变量名表、message.dat，并缓存。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::cmd::qty;
use crate::msg::MessageFile;
use crate::msg::config::Config;
use crate::params::Params;
use crate::scr::SoundLayout;
use crate::scr::disasm::Resources;
use crate::vars::Variables;

use vnab_core::log::{Table, count, note_text, overview, path, size};
use vnab_core::workplace::{Dir, Text};

/// 目录里的项（按名字排序）。目录不存在时是空的；别的读取错误（包括其中一项读不出）报错。
pub fn entries_or_empty(dir: &Path) -> Result<Vec<PathBuf>> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取目录 {}", "Cannot read folder {}", dir.display()))),
    };
    collect(rd, dir)
}

/// 目录里的项（按名字排序）；目录读不了、其中一项读不出都报错。
pub fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let rd = std::fs::read_dir(dir).with_context(|| trf!("无法读取目录 {}", "Cannot read folder {}", dir.display()))?;
    collect(rd, dir)
}

fn collect(rd: std::fs::ReadDir, dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in rd {
        out.push(e.with_context(|| trf!("无法读取目录 {}", "Cannot read folder {}", dir.display()))?.path());
    }
    out.sort();
    Ok(out)
}

/// 读文件；不存在时为 None，别的读取错误报错。
pub fn read_if_exists(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "Cannot read {}", path.display()))),
    }
}

type FileStamp = Option<(u64, u64)>;
type ConfigStamp = (FileStamp, FileStamp);
type CachedMessage = (FileStamp, Option<Arc<MessageFile>>);
type CachedMessageCp = (FileStamp, ConfigStamp, crate::text::Codepage);
type CachedParamUses = (FileStamp, Arc<crate::cmd::scr::ParamUses>);

pub struct GameCtx {
    pub root: Option<PathBuf>,
    pub work: PathBuf,
    params: Option<Arc<Params>>,
    key: Option<Vec<u8>>,
    vars: Option<Arc<Variables>>,
    resources: Option<Resources>,
    config: Option<(ConfigStamp, Arc<Config>)>,
    message: Option<CachedMessage>,
    message_cp: Option<CachedMessageCp>,
    finfo_layout: Option<Option<crate::vars::FinfoLayout>>,
    game_param_uses: Option<CachedParamUses>,
}

impl GameCtx {
    /// `root` 为空时看当前目录是不是游戏目录；工作目录默认 `<游戏>\workplace`。
    pub fn new(root: Option<PathBuf>, work: Option<PathBuf>) -> Result<Self> {
        let root = match root {
            Some(r) if r.is_file() && r.file_name().is_some_and(|n| n.eq_ignore_ascii_case("params.dat")) => r.parent().map(Path::to_path_buf),
            Some(r) if r.join("params.dat").is_file() => Some(r),
            Some(r) => bail!(trf!("{} 不是游戏目录（里面没有 params.dat）", "{} is not a game directory (no params.dat inside)", r.display())),
            None => std::env::current_dir().ok().filter(|d| d.join("params.dat").is_file()),
        };
        if let Some(r) = &root {
            crate::fsx::protect(r);
        }
        let work = match (work, &root) {
            (Some(w), _) => w,
            (None, Some(r)) => r.join("workplace"),
            (None, None) => std::env::current_dir()?.join("workplace"),
        };
        Ok(Self {
            root,
            work,
            params: None,
            key: None,
            vars: None,
            resources: None,
            config: None,
            message: None,
            message_cp: None,
            finfo_layout: None,
            game_param_uses: None,
        })
    }

    pub fn root(&self) -> Result<&Path> {
        self.root.as_deref().context(tr!(
            "这个命令需要游戏目录：用 --game <游戏目录> 指定（目录里要有 params.dat）",
            "This command needs a game directory: pass --game <game dir> (it must contain params.dat)"
        ))
    }

    pub fn path(&self, name: &str) -> Result<PathBuf> {
        Ok(self.root()?.join(name))
    }

    pub fn has_params(&self) -> bool {
        self.params.is_some()
    }

    pub fn set_params(&mut self, params: Arc<Params>) {
        self.params = Some(params);
    }

    pub fn params(&mut self) -> Result<&Params> {
        if self.params.is_none() {
            self.params = Some(Arc::new(Params::load(self.root()?)?));
        }
        self.params.as_deref().context("params")
    }

    pub fn params_arc(&mut self) -> Result<Arc<Params>> {
        let _ = self.params()?;
        self.params.clone().context("params")
    }

    /// LINK 加密条目的密钥；没有游戏目录时为 None。
    pub fn key(&mut self) -> Result<Option<&[u8]>> {
        if self.root.is_none() {
            return Ok(None);
        }
        if self.key.is_none() {
            let key = self.params()?.link_key()?;
            self.key = Some(key);
        }
        Ok(self.key.as_deref())
    }

    /// 变量名表（从主程序里读）。没有游戏目录、目录里没有主程序时是空表；主程序里找不到表就报错。
    pub fn vars(&mut self) -> Result<&Variables> {
        if self.vars.is_none() {
            let v = match self.root.as_deref() {
                Some(root) => Variables::from_game(root)?,
                None => Variables::default(),
            };
            self.vars = Some(Arc::new(v));
        }
        self.vars.as_deref().context("vars")
    }

    pub fn vars_arc(&mut self) -> Result<Arc<Variables>> {
        let _ = self.vars()?;
        self.vars.clone().context("vars")
    }

    fn config_stamp(&self) -> ConfigStamp {
        let wk = Text::Cfg.wk().under(&self.work).join(crate::msg::config::FILE);
        let txt = Text::Cfg.txt().under(&self.work).join(crate::msg::config::FILE);
        (crate::cache::stamp(&wk), crate::cache::stamp(&txt))
    }

    /// 文本配置：工作目录 cfg\wk（没有就 cfg\txt）的 message_config.ini，都没有就是内置默认；按文件大小与修改时间缓存。
    pub fn config(&mut self) -> Result<Arc<Config>> {
        let stamp = self.config_stamp();
        if let Some((cached, cfg)) = &self.config
            && *cached == stamp
        {
            return Ok(cfg.clone());
        }
        let cfg = Arc::new(Config::of_work(&self.work)?);
        self.config = Some((stamp, cfg.clone()));
        Ok(cfg)
    }

    pub fn resources(&mut self) -> Result<&Resources> {
        let r = match self.resources.take() {
            Some(r) => r,
            None => Resources::new(self.params()?),
        };
        Ok(self.resources.insert(r))
    }

    pub fn sounds(&mut self) -> Result<SoundLayout> {
        self.params()?.text_sounds()
    }

    /// 游戏的 message.dat；没有这个文件时为 None，读不了、解析不了报错；按文件大小与修改时间缓存。
    pub fn message(&mut self) -> Result<Option<Arc<MessageFile>>> {
        let path = self.path("message.dat")?;
        let stamp = crate::cache::stamp(&path);
        if let Some((cached, msg)) = &self.message
            && *cached == stamp
        {
            return Ok(msg.clone());
        }
        let msg = match read_if_exists(&path)? {
            Some(bytes) => {
                let parsed = MessageFile::parse(&bytes).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))?;
                Some(Arc::new(parsed))
            }
            None => None,
        };
        self.message = Some((stamp, msg.clone()));
        Ok(msg)
    }

    /// 游戏文本（message.dat）的编码：`given` 给了就用，否则试出来（[`MessageFile::probe`]）并缓存。没有 message.dat 时为 None。
    pub fn text_cp(&mut self, given: Option<crate::text::Codepage>) -> Result<Option<crate::text::Codepage>> {
        let Some(m) = self.message()? else { return Ok(None) };
        if given.is_some() {
            return Ok(given);
        }
        let msg_stamp = self.message.as_ref().and_then(|(s, _)| *s);
        let cfg = self.config()?;
        let cfg_stamp = self.config.as_ref().map_or((None, None), |(s, _)| *s);
        if let Some((ms, cs, cp)) = self.message_cp
            && ms == msg_stamp
            && cs == cfg_stamp
        {
            return Ok(Some(cp));
        }
        let cp = m.probe(Some(self.params()?), &cfg.placeholders)?;
        self.message_cp = Some((msg_stamp, cfg_stamp, cp));
        Ok(Some(cp))
    }

    /// 主程序里的 finfo.ini 布局（只扫描一次并缓存）。
    pub fn finfo_layout(&mut self) -> Result<Option<crate::vars::FinfoLayout>> {
        if let Some(layout) = self.finfo_layout {
            return Ok(layout);
        }
        let layout = crate::vars::finfo_layout(self.root()?)?;
        self.finfo_layout = Some(layout);
        Ok(layout)
    }

    /// 脚本对 global.ini 各游戏参数的读写表（按 scr.arc 文件大小与修改时间缓存）。
    pub fn game_param_uses(&mut self) -> Result<Arc<crate::cmd::scr::ParamUses>> {
        let scr_path = self.path("scr.arc")?;
        let stamp = crate::cache::stamp(&scr_path);
        if let Some((cached, uses)) = &self.game_param_uses
            && *cached == stamp
        {
            return Ok(uses.clone());
        }
        let uses = Arc::new(crate::cmd::scr::game_param_uses(self)?);
        self.game_param_uses = Some((stamp, uses.clone()));
        Ok(uses)
    }

    /// 把 params / 变量表 / 资源名一次准备好（之后只读借用）。
    pub fn prepare_scripts(&mut self) -> Result<()> {
        self.params()?;
        self.vars()?;
        self.resources()?;
        Ok(())
    }

    /// 已准备好的只读部件（先调用 [`GameCtx::prepare_scripts`]）。
    pub fn parts(&self) -> Result<(&Params, &Variables, &Resources)> {
        match (self.params.as_deref(), self.vars.as_deref(), self.resources.as_ref()) {
            (Some(p), Some(v), Some(r)) => Ok((p, v, r)),
            _ => bail!("{}", tr!("脚本上下文还没准备好", "script context not prepared")),
        }
    }

    /// 工作目录里的一个位置（[`vnab_core::workplace`]）。
    pub fn dir(&self, d: Dir) -> PathBuf {
        d.under(&self.work)
    }

    /// 一类文本的导出原稿目录（`<类>\txt`）。
    pub fn text_txt(&self, t: Text) -> PathBuf {
        t.txt().under(&self.work)
    }

    /// 回读一个文本文件：`<类>\wk\<rel>`，工作稿里没有时先从 txt 复制（[`vnab_core::workplace::wk_file`]）。
    pub fn wk_file(&self, t: Text, rel: &str, task: &vnab_core::Task) -> Result<PathBuf> {
        vnab_core::workplace::wk_file(&self.work, t, Path::new(rel), task)
    }

    /// 回读整个目录：`<类>\wk\<sub>`（`sub` 空 = 整个），txt 里有、wk 里没有的先复制过去（[`vnab_core::workplace::wk_dir`]）。
    pub fn wk_dir(&self, t: Text, sub: &str, task: &vnab_core::Task) -> Result<PathBuf> {
        vnab_core::workplace::wk_dir(&self.work, t, Path::new(sub), task)
    }

    /// 命令行点名的文件、目录：在 `<类>\wk` 下而还没有的，先从 txt 里对应的复制过来（工作稿的规矩）；别处的照用。
    pub fn resolve_wk(&self, t: Text, path: PathBuf, task: &vnab_core::Task) -> Result<PathBuf> {
        let wk = t.wk().under(&self.work);
        let Ok(rel) = path.strip_prefix(&wk) else { return Ok(path) };
        if path.try_exists().with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))? {
            return Ok(path);
        }
        if t.txt().under(&self.work).join(rel).is_dir() {
            vnab_core::workplace::wk_dir(&self.work, t, rel, task)
        } else {
            vnab_core::workplace::wk_file(&self.work, t, rel, task)
        }
    }

    /// 输出里路径相对谁写（[`vnab_core::log::path`]）：工作目录，再是游戏目录。
    pub fn bases(&self) -> Vec<&Path> {
        std::iter::once(self.work.as_path()).chain(self.root.as_deref()).collect()
    }

    /// 路径照 [`GameCtx::bases`] 写成相对的。
    pub fn shown(&self, p: &Path) -> String {
        path(p, &self.bases())
    }

    /// 游戏显示名（标题），没有时用目录名。
    pub fn title(&mut self) -> String {
        if let Ok(p) = self.params()
            && !p.system.title.is_empty()
        {
            return p.system.title.clone();
        }
        self.root.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// 游戏分析的一条：名目、值（要补充的接在 ` — ` 后面）、依据（这一条是从哪来的）。
#[derive(Debug, Clone, Default)]
pub struct Fact {
    pub label: String,
    pub value: String,
    /// 依据（键值块里显示成 `— 依据：…`）；空 = 不写。
    pub note: String,
    /// 值里缩短了的东西的全文（完整路径）。
    pub full: String,
    /// 要注意（读不出、不完整）。
    pub warn: bool,
}

/// 单个封包的解析摘要（供概览与 `info` 复用）。
#[derive(Debug, Clone)]
pub struct ArcSummary {
    pub version: u8,
    pub entries: usize,
    pub encrypted: usize,
    pub compression: String,
    pub bytes: u64,
    pub truncated: Option<usize>,
}

/// 游戏目录里的一个 LINK 封包。
#[derive(Debug, Clone)]
pub struct ArcFact {
    /// 文件名（`bgd.arc`）。
    pub name: String,
    pub path: PathBuf,
    /// 读出来的封包摘要。
    pub parsed: std::result::Result<ArcSummary, String>,
    /// 条目表断掉的位置（文件不完整）。
    pub truncated: Option<usize>,
}

impl ArcFact {
    /// 有问题时的一句话（不完整、打不开）。
    pub fn problem(&self) -> Option<String> {
        match (&self.parsed, self.truncated) {
            (Err(e), _) => Some(trf!("{}：无法打开（{e}）", "{}: cannot be opened ({e})", self.name)),
            (Ok(_), Some(at)) => Some(trf!("{}：条目表在 0x{at:X} 处截断", "{}: entry table truncated at 0x{at:X}", self.name)),
            _ => None,
        }
    }
}

/// 供控制台概览组装的结构化字段（避免从自然语言说明文本反解析）。
#[derive(Debug, Clone, Default)]
struct OverviewDetails {
    /// `params.dat` 原始文件头（如 `[SCR-PARAMS]v05.8`）与版本短名（如 `v05.8`）。
    params_header: Option<String>,
    params_version: Option<String>,
    /// 游戏标题（含副标题）与品牌。
    title: String,
    brand: String,
    /// 默认主角姓名。
    default_name: String,
    /// 画面分辨率 `(宽, 高)`。
    screen: Option<(u32, u32)>,
    /// Pattern 与图层组数量。
    composition: Option<(usize, usize)>,
    /// 封包密钥：`Ok(Some(字节数))` 有效密钥，`Ok(None)` 无密钥，`Err(原因)` 解码失败。
    key: Option<std::result::Result<Option<usize>, String>>,
    /// `message.dat` 摘要：`(版本, 正文数, 人名数, 选项数)`。
    message: Option<(String, usize, usize, usize)>,
    /// 自动检测的文本编码（`Ok(编码名)` 或 `Err(原因)`）。
    encoding: Option<std::result::Result<String, String>>,
    /// 主程序中的变量名数量。
    var_names: Option<usize>,
    /// 各项警告（读取失败、列举失败等）。
    warnings: Vec<String>,
}

/// 游戏分析：键值块的各项、各封包。
#[derive(Debug, Clone, Default)]
pub struct Overview {
    pub facts: Vec<Fact>,
    pub archives: Vec<ArcFact>,
    details: OverviewDetails,
}

/// 分析一个游戏目录（`info` 和资源浏览器控制台的“游戏分析”共用，复用磁盘封包索引缓存）。
/// 只读，出错的项写成告警，不中断。
pub fn analyze(root: &Path, work: &Path) -> Overview {
    analyze_with(root, work, None, |arc| {
        let (a, bytes) = crate::compose::load_archive_cached(arc)?;
        let encrypted = a.entries.iter().filter(|e| e.is_keyed(a.version)).count();
        Ok(ArcSummary { version: a.version, entries: a.entries.len(), encrypted, compression: a.compression_summary(), bytes, truncated: a.truncated })
    })
}

/// 同 [`analyze`]，支持复用已加载的 `Params` 与封包打开器（如资源浏览器的 `Vfs` 与磁盘索引缓存）。
pub fn analyze_with(
    root: &Path, work: &Path, cached_params: Option<Result<std::sync::Arc<Params>>>, mut inspect_arc: impl FnMut(&Path) -> Result<ArcSummary>,
) -> Overview {
    let mut details = OverviewDetails::default();
    let loaded_params: Result<std::sync::Arc<Params>, String> = match cached_params {
        Some(r) => r.map_err(|e| format!("{e:#}")),
        None => Params::load(root).map(std::sync::Arc::new).map_err(|e| format!("{e:#}")),
    };
    match &loaded_params {
        Ok(p) => {
            let g = &p.system;
            let full_title = format!("{} {}", g.title, g.append_title).trim().to_owned();
            details.params_header = Some(p.header.clone());
            details.params_version = p.header.strip_prefix("[SCR-PARAMS]").filter(|s| !s.is_empty()).map(str::to_owned);
            details.title = full_title;
            details.brand.clone_from(&g.brand);
            details.default_name = format!("{}{}", g.family_name, g.given_name);
            details.screen = Some((g.width, g.height));
            details.composition = Some((p.pattern.items.len(), p.pattern.layer_sets.len()));
            let key_detail = match p.link_key() {
                Ok(k) => Ok(Some(k.len())),
                Err(_) if p.system.key.is_empty() => Ok(None),
                Err(e) => Err(format!("{e:#}")),
            };
            details.key = Some(key_detail);
        }
        Err(e) => {
            details.warnings.push(trf!("params.dat：无法读取（{e}）", "params.dat: cannot be read ({e})"));
        }
    }
    match read_if_exists(&root.join("message.dat")).and_then(|b| b.map(|b| MessageFile::parse(&b)).transpose()) {
        Ok(None) => {}
        Ok(Some(m)) => {
            let ver = String::from_utf8_lossy(&m.version).into_owned();
            details.message = Some((ver, m.bodies.len(), m.names.len(), m.choices.len()));
            let probed = match &loaded_params {
                Ok(p) => Config::of_work(work).and_then(|c| m.probe(Some(p.as_ref()), &c.placeholders)),
                Err(e) => Err(anyhow::anyhow!("{e}")),
            };
            details.encoding = Some(match probed {
                Ok(cp) => Ok(cp.name().to_owned()),
                Err(e) => Err(format!("{e:#}")),
            });
        }
        Err(e) => {
            details.warnings.push(trf!("message.dat：无法读取（{e:#}）", "message.dat: cannot be read ({e:#})"));
        }
    }
    match Variables::from_game(root) {
        Ok(v) if !v.names.is_empty() => details.var_names = Some(v.names.len()),
        Ok(_) => {}
        Err(e) => details.warnings.push(trf!("变量名：无法读取（{e:#}）", "Variables: cannot be read ({e:#})")),
    }
    let arcs = archives(root).unwrap_or_else(|e| {
        details.warnings.push(trf!("封包：无法列出（{e:#}）", "Archives: cannot be listed ({e:#})"));
        Vec::new()
    });
    let mut list = Vec::new();
    for arc in arcs {
        let name = arc.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (parsed, truncated) = match inspect_arc(&arc) {
            Ok(s) => {
                let t = s.truncated;
                (Ok(s), t)
            }
            Err(e) => (Err(format!("{e:#}")), None),
        };
        list.push(ArcFact { name, path: arc, parsed, truncated });
    }

    let mut o = Overview { facts: Vec::new(), archives: list, details };
    o.facts = o.build_cli_facts();
    o
}

impl Overview {
    fn archive_stats(&self) -> (Option<u8>, bool, usize, usize, usize, Vec<String>) {
        let mut ver_counts: BTreeMap<u8, usize> = BTreeMap::new();
        let mut total_members = 0usize;
        let mut total_encrypted = 0usize;
        let mut encrypted_arcs = 0usize;
        let mut warnings = self.details.warnings.clone();
        for a in &self.archives {
            match &a.parsed {
                Ok(s) => {
                    *ver_counts.entry(s.version).or_default() += 1;
                    total_members += s.entries;
                    total_encrypted += s.encrypted;
                    if s.encrypted > 0 {
                        encrypted_arcs += 1;
                    }
                    if let Some(at) = a.truncated {
                        warnings.push(trf!("{}：条目表在 0x{at:X} 处截断", "{}: entry table truncated at 0x{at:X}", a.name));
                    }
                }
                Err(e) => warnings.push(trf!("{}：无法读取（{e}）", "{}: cannot be read ({e})", a.name)),
            }
        }
        let mixed_versions = ver_counts.len() > 1;
        let dominant_link = ver_counts.into_iter().max_by_key(|&(v, c)| (c, v)).map(|(v, _)| v);
        (dominant_link, mixed_versions, total_members, total_encrypted, encrypted_arcs, warnings)
    }

    fn key_fact(&self, encrypted_arcs: usize, total_encrypted: usize) -> Option<(String, bool)> {
        self.details.key.as_ref().map(|res| match res {
            Ok(Some(len)) if total_encrypted > 0 => (
                trf!(
                    "XOR 密钥表 {}（{} · {}）",
                    "XOR key table {} ({} · {})",
                    size(*len as u64),
                    qty(encrypted_arcs, "封包", "archives"),
                    qty(total_encrypted, "成员", "members")
                ),
                false,
            ),
            Ok(Some(len)) => (trf!("XOR 密钥表 {}（未启用）", "XOR key table {} (unused)", size(*len as u64)), false),
            Ok(None) => (tr!("无", "None").to_owned(), false),
            Err(e) => (trf!("无法解码：{e}", "cannot decode: {e}"), true),
        })
    }

    fn script_fact(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(Ok(s)) = self.archives.iter().find(|a| a.name.eq_ignore_ascii_case("scr.arc")).map(|a| &a.parsed) {
            parts.push(qty(s.entries, "脚本", "scripts"));
        }
        if let Some(v) = self.details.var_names
            && v > 0
        {
            parts.push(qty(v, "变量名", "variables"));
        }
        if parts.is_empty() { None } else { Some(parts.join(" · ")) }
    }

    fn text_fact(&self) -> Option<(String, bool)> {
        let (ver, bodies, names, choices) = self.details.message.as_ref()?;
        let ver_tag = if ver.starts_with('v') { ver.clone() } else { format!("v{ver}") };
        let mut stats = vec![trf!("正文 {}", "bodies {}", count(*bodies))];
        if *names > 0 {
            stats.push(trf!("人名 {}", "names {}", count(*names)));
        }
        if *choices > 0 {
            stats.push(trf!("选项 {}", "choices {}", count(*choices)));
        }
        match &self.details.encoding {
            Some(Ok(cp)) => Some((format!("message.dat {ver_tag} · {cp}（{}）", stats.join(" · ")), false)),
            Some(Err(e)) => {
                Some((trf!("message.dat {ver_tag}（{}；编码未知：{e}）", "message.dat {ver_tag} ({}; unknown encoding: {e})", stats.join(" · ")), true))
            }
            None => Some((format!("message.dat {ver_tag}（{}）", stats.join(" · ")), false)),
        }
    }

    fn build_cli_facts(&self) -> Vec<Fact> {
        let d = &self.details;
        let (dominant_link, _, _, total_encrypted, encrypted_arcs, _) = self.archive_stats();
        let mut facts = Vec::new();
        let mut add = |label: &str, value: String, warn: bool| {
            facts.push(Fact { label: label.to_owned(), value, note: String::new(), full: String::new(), warn });
        };

        let eng = crate::engine::ENGINE_NAME;
        let ver_part = match (&d.params_version, dominant_link) {
            (Some(v), Some(lv)) => format!("{eng} · {v}（LINK{lv}）"),
            (Some(v), None) => format!("{eng} · {v}"),
            (None, Some(lv)) => format!("{eng}（LINK{lv}）"),
            (None, None) => eng.to_owned(),
        };
        add(tr!("引擎", "Engine"), ver_part, false);

        if !d.title.is_empty() {
            let meta = match (!d.brand.is_empty(), d.screen.filter(|&(w, h)| w > 0 || h > 0)) {
                (true, Some((w, h))) => format!("{}（{} · {w}×{h}）", d.title, d.brand),
                (true, None) => format!("{}（{}）", d.title, d.brand),
                (false, Some((w, h))) => format!("{}（{w}×{h}）", d.title),
                (false, None) => d.title.clone(),
            };
            add(tr!("游戏", "Game"), meta, false);
        }
        if !d.default_name.is_empty() {
            add(tr!("默认人名", "Default name"), d.default_name.clone(), false);
        }
        if let Some((pat, sets)) = d.composition {
            add(tr!("合成方案", "Composition"), trf!("Pattern {} · 图层组 {}", "Pattern {} · layer sets {}", count(pat), count(sets)), false);
        }
        if let Some((v, w)) = self.key_fact(encrypted_arcs, total_encrypted) {
            add(tr!("加密", "Encryption"), v, w);
        }
        if let Some(scr) = self.script_fact() {
            add(tr!("脚本", "Scripts"), scr, false);
        }
        if let Some((txt, w)) = self.text_fact() {
            add(tr!("文本", "Text"), txt, w);
        }
        for w in &d.warnings {
            add(tr!("警告", "Warning"), w.clone(), true);
        }
        facts
    }

    /// 构建与 GUI 概览和 CLI `info` 共享的对齐封包表（`封包 | 成员> | 大小> | 压缩 | 加密`；混用多版本时追加 `版本` 列）。
    #[must_use]
    pub fn archives_table(&self) -> (Table, usize) {
        let (_, mixed_versions, total_members, _, _, _) = self.archive_stats();
        let mut cols: Vec<&str> =
            vec![tr!("封包", "Archive"), tr!("成员>", "Members>"), tr!("大小>", "Size>"), tr!("压缩", "Compression"), tr!("加密", "Encryption")];
        if mixed_versions {
            cols.push(tr!("版本", "Version"));
        }
        let mut table = Table::new(&cols);
        for a in &self.archives {
            match &a.parsed {
                Ok(s) => {
                    let enc_cell = if a.truncated.is_some() {
                        tr!("截断", "Truncated").to_owned()
                    } else if s.encrypted > 0 {
                        format!("XOR ({})", count(s.encrypted))
                    } else {
                        tr!("无", "None").to_owned()
                    };
                    let mut row = vec![a.name.clone(), count(s.entries), size(s.bytes), s.compression.clone(), enc_cell];
                    if mixed_versions {
                        row.push(format!("LINK{}", s.version));
                    }
                    table.row(row);
                }
                Err(_) => {
                    let bytes = std::fs::metadata(&a.path).map_or(0, |m| m.len());
                    let mut row = vec![
                        a.name.clone(),
                        String::new(),
                        if bytes > 0 { size(bytes) } else { String::new() },
                        String::new(),
                        tr!("无法读取", "Unreadable").to_owned(),
                    ];
                    if mixed_versions {
                        row.push(String::new());
                    }
                    table.row(row);
                }
            }
        }
        (table, total_members)
    }

    /// 资源浏览器控制台的结构化概览（顶栏徽章、悬停卡片、精简键值与对齐封包表，不含存档）。
    pub fn to_overview(&self, _root: &Path, _work: &Path) -> Vec<(String, String)> {
        let d = &self.details;
        let mut out = Vec::new();
        let (dominant_link, _, total_members, total_encrypted, encrypted_arcs, warnings) = self.archive_stats();

        let badge = if let Some(v) = &d.params_version {
            format!("params · {v}")
        } else if let Some(lv) = dominant_link {
            format!("params · LINK{lv}")
        } else {
            "params".to_owned()
        };
        let title = match &d.params_version {
            Some(v) => format!("{} · {v}", crate::engine::ENGINE_NAME),
            None => crate::engine::ENGINE_NAME.to_owned(),
        };
        let arc_qty = qty(self.archives.len(), "封包", "archives");
        let summary = match (dominant_link, total_encrypted > 0) {
            (Some(lv), true) => format!("LINK{lv} · XOR · {arc_qty}"),
            (Some(lv), false) => format!("LINK{lv} · {} · {arc_qty}", tr!("无加密", "Plain")),
            (None, true) => format!("XOR · {arc_qty}"),
            (None, false) => arc_qty,
        };

        let key_entry = self.key_fact(encrypted_arcs, total_encrypted);
        let text_entry = self.text_fact();
        let enc_warn = matches!(d.encoding, Some(Err(_)));
        let key_warn = key_entry.as_ref().is_some_and(|(_, w)| *w);
        let has_warn = !warnings.is_empty() || key_warn || enc_warn;

        let first_warn =
            warnings.first().cloned().or_else(|| key_entry.as_ref().filter(|(_, w)| *w).map(|(v, _)| trf!("加密：{v}", "Encryption: {v}"))).or_else(
                || match &d.encoding {
                    Some(Err(e)) => Some(trf!("编码未知：{e}", "Unknown encoding: {e}")),
                    _ => None,
                },
            );

        // 顶栏引擎徽章悬停卡片：精简 4 行核心摘要。
        let mut tip_lines = vec![title.clone()];
        let pack_line = match dominant_link {
            Some(lv) => trf!(
                "封包：LINK{lv}（{} · {}）",
                "Archives: LINK{lv} ({} · {})",
                qty(self.archives.len(), "封包", "archives"),
                qty(total_members, "成员", "members")
            ),
            None => trf!("封包：{} · {}", "Archives: {} · {}", qty(self.archives.len(), "封包", "archives"), qty(total_members, "成员", "members")),
        };
        tip_lines.push(pack_line);
        if let Some((key_val, _)) = &key_entry {
            tip_lines.push(trf!("加密：{}", "Encryption: {}", key_val));
        }
        if let Some(Ok(cp)) = &d.encoding {
            tip_lines.push(trf!("编码：{}", "Encoding: {}", cp));
        }
        if let Some(w) = &first_warn {
            tip_lines.push(trf!("警告：{}", "Warning: {}", w));
        }

        overview::push_badge(&mut out, badge);
        overview::push_title(&mut out, title);
        overview::push_summary(&mut out, summary);
        if has_warn {
            overview::push_warn_level(&mut out);
        }
        overview::push_tip(&mut out, tip_lines.join("\n"));

        if !d.title.is_empty() {
            let val = match d.screen.filter(|&(w, h)| w > 0 || h > 0) {
                Some((w, h)) => format!("{}（{w}×{h}）", d.title),
                None => d.title.clone(),
            };
            overview::push_pair(&mut out, tr!("游戏", "Game"), val);
        }
        if let Some((key_val, is_warn)) = key_entry {
            if is_warn {
                overview::push_warn_pair(&mut out, tr!("加密", "Encryption"), key_val);
            } else {
                overview::push_pair(&mut out, tr!("加密", "Encryption"), key_val);
            }
        }
        if let Some(scr) = self.script_fact() {
            overview::push_pair(&mut out, tr!("脚本", "Scripts"), scr);
        }
        if let Some((txt, is_warn)) = text_entry {
            if is_warn {
                overview::push_warn_pair(&mut out, tr!("文本", "Text"), txt);
            } else {
                overview::push_pair(&mut out, tr!("文本", "Text"), txt);
            }
        }
        for w in warnings {
            overview::push_warn_pair(&mut out, tr!("警告", "Warning"), w);
        }

        if !self.archives.is_empty() {
            let (table, _) = self.archives_table();
            overview::push_table(&mut out, &table);
        }
        out
    }

    /// 扁平化的游戏分析键值对：（名目，一句话），每个封包一条。
    pub fn lines(&self, root: &Path, work: &Path) -> Vec<(String, String)> {
        let mut out =
            vec![(tr!("游戏目录", "Game folder").to_owned(), path(root, &[root])), (tr!("工作目录", "Work folder").to_owned(), work_value(root, work))];
        for f in &self.facts {
            let text = if f.note.is_empty() { f.value.clone() } else { format!("{}  {}", f.value, note_text(&f.note)) };
            out.push((f.label.clone(), text));
        }
        for a in &self.archives {
            let text = match (&a.parsed, a.problem()) {
                (_, Some(p)) => p,
                (Ok(s), None) => {
                    let enc = if s.encrypted > 0 { format!("XOR ({})", count(s.encrypted)) } else { tr!("无", "None").to_owned() };
                    format!("LINK{} · {} · {} · {} · {enc}", s.version, qty(s.entries, "成员", "members"), size(s.bytes), s.compression)
                }
                (Err(e), None) => e.clone(),
            };
            out.push((a.name.clone(), text));
        }
        out
    }
}

/// 工作目录的写法：相对游戏目录；还没建的补一句。
pub fn work_value(root: &Path, work: &Path) -> String {
    let shown = path(work, &[root]);
    if work.is_dir() { shown } else { trf!("{shown} — 还没建，第一次导出时建", "{shown} — not created yet, made on the first export") }
}

/// 文件头是 `LINK`（汉化插件之类的同名 .arc 不算）。文件不到 4 字节就不是；打不开、读不了报错。
pub fn is_link(path: &Path) -> Result<bool> {
    let mut head = [0u8; 4];
    let mut f = std::fs::File::open(path).with_context(|| trf!("无法打开 {}", "Cannot open {}", path.display()))?;
    match std::io::Read::read_exact(&mut f, &mut head) {
        Ok(()) => Ok(&head == b"LINK"),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "Cannot read {}", path.display()))),
    }
}

/// 找出游戏目录下所有 .arc（按名字排序）。只认文件头是 `LINK` 的；目录或文件读不了报错。
pub fn archives(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in entries(root)? {
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("arc")) && p.is_file() && is_link(&p)? {
            out.push(p);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vnab_core::Task;
    use vnab_core::workplace::Text;

    use super::GameCtx;

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 回读读工作稿：命令行点名的 wk 文件还没有时先从 txt 复制，已有的不覆盖；wk 之外的路径照用；两边都没有报错。
    #[test]
    fn named_working_copies() {
        let t = Tmp(std::env::temp_dir().join(format!("vnab-params-wk-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let game = GameCtx::new(None, Some(t.0.clone())).unwrap();
        let task = Task::silent();
        let wk = Text::Msg.wk().under(&t.0).join("message.txt");
        assert!(game.resolve_wk(Text::Msg, wk.clone(), &task).is_err(), "txt、wk 都没有");
        crate::fsx::write(&game.text_txt(Text::Msg).join("message.txt"), b"exported").unwrap();
        assert_eq!(game.resolve_wk(Text::Msg, wk.clone(), &task).unwrap(), wk);
        assert_eq!(std::fs::read(&wk).unwrap(), b"exported");
        std::fs::write(&wk, b"translated").unwrap();
        crate::fsx::write(&game.text_txt(Text::Msg).join("message.txt"), b"exported again").unwrap();
        assert_eq!(game.wk_file(Text::Msg, "message.txt", &task).unwrap(), wk);
        assert_eq!(std::fs::read(&wk).unwrap(), b"translated", "wk 里已有的不覆盖");
        let elsewhere = t.0.join("other.txt");
        assert_eq!(game.resolve_wk(Text::Msg, elsewhere.clone(), &task).unwrap(), elsewhere);
        // 整个目录：存档的工作稿。
        crate::fsx::write(&game.text_txt(Text::Save).join("Save").join("env.toml"), b"x").unwrap();
        let dir = Text::Save.wk().under(&t.0).join("Save");
        assert_eq!(game.resolve_wk(Text::Save, dir.clone(), &task).unwrap(), dir);
        assert!(dir.join("env.toml").is_file());
    }
}
