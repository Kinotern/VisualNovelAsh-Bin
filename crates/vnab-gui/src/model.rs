//! 浏览器的非 GUI 逻辑：列出位置、打开游戏、未识别游戏外文件的通用预览与导出。全部逻辑在后台工作线程执行。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, EngineSettings, Frame, Item, ItemKind, Loc, Media, MovieSource, Tag, setting_str};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{self, Game};
use vnab_core::log::{Cat, Line};

/// 已打开游戏的全局缓存，供所有分栏与预览共享（每个游戏仅挂载一次封包）。
fn games() -> &'static Mutex<HashMap<PathBuf, Arc<dyn Game>>> {
    static G: OnceLock<Mutex<HashMap<PathBuf, Arc<dyn Game>>>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 目录签名 `(目录 mtime 纳秒, 排序后的 (子目录名, 子目录 mtime 纳秒))`，用于缓存 `identify_folder` 结果。
type DirSig = (u128, Vec<(std::ffi::OsString, u128)>);

fn identify_cache() -> &'static Mutex<HashMap<PathBuf, (DirSig, engine::Folder)>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, (DirSig, engine::Folder)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mtime_nanos(m: &std::fs::Metadata) -> u128 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
}

fn dir_sig(dir: &Path) -> Option<DirSig> {
    let meta = std::fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let dir_m = mtime_nanos(&meta);
    let mut children = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            if let Ok(m) = entry.metadata()
                && m.is_dir()
            {
                children.push((entry.file_name(), mtime_nanos(&m)));
            }
        }
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));
    Some((dir_m, children))
}

fn identify_folder_cached(dir: &Path, task: &Task) -> Result<engine::Folder> {
    let sig = dir_sig(dir);
    if let Some(s) = &sig
        && let Some((cached_sig, folder)) = identify_cache().lock().unwrap_or_else(PoisonError::into_inner).get(dir)
        && cached_sig == s
    {
        return Ok(folder.clone());
    }
    // 阶段名先由宿主给：引擎（和旧插件）不报进度时，界面照样标明在做什么（不确定的进度）。
    task.stage(tr!("识别引擎", "Identifying the engine"), 0);
    let found = engine::identify_folder(dir, task);
    task.end_quiet();
    let folder = found?;
    if let Some(s) = sig
        && !task.is_cancelled()
    {
        identify_cache().lock().unwrap_or_else(PoisonError::into_inner).insert(dir.to_path_buf(), (s, folder.clone()));
    }
    Ok(folder)
}

/// 清除已打开游戏与目录识别缓存（用于设置变更或磁盘文件更新时）。
pub fn forget_games() {
    games().lock().unwrap_or_else(PoisonError::into_inner).clear();
    identify_cache().lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// 正在做的读取（打开游戏）：同一个键（游戏目录）同时只做一份，后来的等同一份、用同一个任务（界面把那一栏的进度和
/// “停止”换成这个任务的）。只有这个任务被取消（用户点停止、关窗口）才停；切到别处、点别的栏都不停。做完从表里拿掉
/// （结果由调用者缓存：打开的游戏在 [`games`] 里）。
pub struct Loads<V> {
    map: Mutex<HashMap<PathBuf, Arc<Load<V>>>>,
}

struct Load<V> {
    task: Task,
    /// 结果：值，或（错误文字，是不是取消）。
    result: Mutex<Option<std::result::Result<V, (String, bool)>>>,
    done: std::sync::Condvar,
}

impl<V: Clone> Default for Loads<V> {
    fn default() -> Self {
        Self { map: Mutex::new(HashMap::new()) }
    }
}

impl<V: Clone> Loads<V> {
    /// 有正在做的就等它（先调 `joined` 交出它的任务），没有就用 `task` 做 `f`。等的那一方只在那个任务停下时才停。
    pub fn run(&self, key: &Path, task: &Task, joined: &dyn Fn(&Task), f: impl FnOnce(&Task) -> Result<V>) -> Result<V> {
        let (load, mine) = {
            let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(key) {
                Some(l) => (l.clone(), false),
                None => {
                    let l = Arc::new(Load { task: task.clone(), result: Mutex::new(None), done: std::sync::Condvar::new() });
                    map.insert(key.to_path_buf(), l.clone());
                    (l, true)
                }
            }
        };
        if mine {
            let r = f(task);
            let cancelled = r.as_ref().err().is_some_and(|e| task.is_cancelled() || vnab_core::task::is_cancelled(e));
            *load.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(match &r {
                Ok(v) => Ok(v.clone()),
                Err(e) => Err((format!("{e:#}"), cancelled)),
            });
            self.map.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
            load.done.notify_all();
            return r;
        }
        joined(&load.task);
        let mut slot = load.result.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match slot.as_ref() {
                Some(Ok(v)) => return Ok(v.clone()),
                Some(Err((_, true))) => return Err(vnab_core::task::Cancelled.into()),
                Some(Err((e, false))) => return Err(anyhow::anyhow!("{e}")),
                None => slot = load.done.wait(slot).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }

    /// 全部停下（关窗口时）。
    pub fn cancel_all(&self) {
        for l in self.map.lock().unwrap_or_else(PoisonError::into_inner).values() {
            l.task.cancel();
        }
    }
}

/// 正在打开的游戏（按游戏目录）。
pub fn openings() -> &'static Loads<Arc<dyn Game>> {
    static L: OnceLock<Loads<Arc<dyn Game>>> = OnceLock::new();
    L.get_or_init(Loads::default)
}

/// 同一块盘上同时只打开一个游戏（大游戏一起读，磁头来回跳反而都慢；各自按封包顺序读）。键是盘符（路径的第一段）。
struct Disks {
    busy: Mutex<HashSet<std::ffi::OsString>>,
    free: std::sync::Condvar,
}

fn disks() -> &'static Disks {
    static D: OnceLock<Disks> = OnceLock::new();
    D.get_or_init(|| Disks { busy: Mutex::new(HashSet::new()), free: std::sync::Condvar::new() })
}

/// 占着这块盘，放开时让下一个。
struct DiskTurn(std::ffi::OsString);

impl Drop for DiskTurn {
    fn drop(&mut self) {
        disks().busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
        disks().free.notify_all();
    }
}

/// 等到轮到这块盘（等的时候报一个阶段；取消了返回错）。
fn disk_turn(root: &Path, task: &Task) -> Result<DiskTurn> {
    let key = root.components().next().map_or_else(Default::default, |c| c.as_os_str().to_ascii_uppercase());
    let d = disks();
    let mut busy = d.busy.lock().unwrap_or_else(PoisonError::into_inner);
    let mut waiting = false;
    while busy.contains(&key) {
        if !waiting {
            waiting = true;
            task.stage(tr!("等同一块盘上的读取做完", "Waiting for the other read on the same disk"), 0);
        }
        busy = d.free.wait_timeout(busy, std::time::Duration::from_millis(25)).unwrap_or_else(PoisonError::into_inner).0;
        task.check()?;
    }
    busy.insert(key.clone());
    Ok(DiskTurn(key))
}

/// [`game_for`] 返回值：当前游戏，或多游戏父目录下识别出的子游戏列表。
pub type GameFor = (Option<Arc<dyn Game>>, Vec<engine::Identified>);

/// 列出时给界面的回调：`noted` 在认出是游戏、还没打开时就调（顶栏马上显示引擎名和游戏目录）；`joined` 在这个游戏
/// 已经有一份读取在做、这次改为等它时调，交出那份读取的任务（那一栏的进度、“停止”换成它的）。
#[derive(Clone, Copy)]
pub struct Hooks<'a> {
    pub noted: &'a dyn Fn(&engine::Identified),
    pub joined: &'a dyn Fn(&Task),
}

impl Hooks<'_> {
    pub const NONE: Hooks<'static> = Hooks { noted: &|_| {}, joined: &|_| {} };
}

/// 根据目录特征识别并打开所属游戏（仅打开一次）。多游戏合集目录（[`engine::Folder::Games`]）不属于任一单个游戏，
/// 但会返回其下全部已识别游戏供列表标注。同一个游戏仅打开一份（[`openings`]），同盘串行打开（[`disk_turn`]）；
/// 返回值第二项为后续复用的任务句柄（若等待了其他并发读取，则为该次读取的任务）。
pub fn game_for(dir: &Path, task: &Task, hooks: Hooks<'_>) -> Result<(GameFor, Task)> {
    let id = match identify_folder_cached(dir, task)? {
        engine::Folder::Game(id) => id,
        engine::Folder::Games(games) => return Ok(((None, games), task.clone())),
        engine::Folder::Unknown => return Ok(((None, Vec::new()), task.clone())),
    };
    (hooks.noted)(&id);
    if let Some(g) = games().lock().unwrap_or_else(PoisonError::into_inner).get(&id.root) {
        return Ok(((Some(g.clone()), Vec::new()), task.clone()));
    }
    task.check()?;
    let using = Mutex::new(task.clone());
    let joined = |t: &Task| {
        *using.lock().unwrap_or_else(PoisonError::into_inner) = t.clone();
        (hooks.joined)(t);
    };
    let g = openings().run(&id.root, task, &joined, |task| {
        let _turn = disk_turn(&id.root, task)?;
        // 等的时候别人可能已经打开了它（不会：同一个游戏只有一份在做；这里只是排队等盘）。
        task.stage(tr!("打开游戏", "Opening the game"), 0);
        let g = id.engine.open_task(&id.root, task);
        task.end_quiet();
        let g = g?;
        vnab_core::fsx::protect(&id.root);
        games().lock().unwrap_or_else(PoisonError::into_inner).insert(id.root.clone(), g.clone());
        Ok(g)
    })?;
    let task = using.into_inner().unwrap_or_else(PoisonError::into_inner);
    Ok(((Some(g), Vec::new()), task))
}

/// 多游戏目录：为每个游戏子目录打上引擎名标签（悬停显示识别依据）；各子目录打开时彼此独立，不与父目录合并。
fn mark_games(items: &mut [Item], games: &[engine::Identified]) {
    for it in items {
        let Loc::Path(p) = &it.loc else { continue };
        if let Some(g) = games.iter().find(|g| g.root == *p) {
            let detail =
                trf!("一个游戏（{}），打开它看它自己的资源", "A game of its own ({}); open it to browse its resources", g.evidence.join(tr!("；", "; ")));
            it.tag.origin = Some(vnab_core::browse::Origin { label: g.engine.name().to_owned(), detail, missing: false });
        }
    }
}

/// 查询此前已打开的游戏实例（供起始位置菜单在 UI 线程直接复用，无需重复识别）。
pub fn cached_game(root: &Path) -> Option<Arc<dyn Game>> {
    games().lock().unwrap_or_else(PoisonError::into_inner).get(root).cloned()
}

/// 游戏外的文件按扩展名分的内容种类：只认宿主自己的预览（[`generic`]）读得了的标准格式，别的不说。
#[must_use]
pub fn is_generic_image_ext(e: &str) -> bool {
    matches!(
        e,
        "png"
            | "apng"
            | "jpg"
            | "jpeg"
            | "jpe"
            | "jfif"
            | "bmp"
            | "dib"
            | "gif"
            | "webp"
            | "tga"
            | "tif"
            | "tiff"
            | "ico"
            | "cur"
            | "dds"
            | "qoi"
            | "pbm"
            | "pgm"
            | "ppm"
            | "pam"
            | "pnm"
            | "ff"
            | "hdr"
            | "exr"
            | "psd"
            | "ktx"
            | "ktx2"
            | "avif"
            | "heic"
            | "heif"
    )
}

pub fn is_generic_audio_ext(e: &str) -> bool {
    matches!(
        e,
        "ogg"
            | "oga"
            | "wav"
            | "wave"
            | "mp3"
            | "mp2"
            | "mp1"
            | "aac"
            | "adts"
            | "m4a"
            | "m4b"
            | "m4r"
            | "wma"
            | "flac"
            | "opus"
            | "ac3"
            | "eac3"
            | "aif"
            | "aiff"
            | "aifc"
            | "au"
            | "snd"
            | "mka"
            | "weba"
            | "alac"
            | "amr"
            | "ape"
            | "wv"
            | "tta"
            | "caf"
            | "spx"
            | "dts"
            | "mpc"
    )
}

pub fn is_generic_video_ext(e: &str) -> bool {
    matches!(
        e,
        "mp4"
            | "m4v"
            | "webm"
            | "mpg"
            | "mpeg"
            | "mpe"
            | "m1v"
            | "m2v"
            | "mpv"
            | "vob"
            | "ts"
            | "mts"
            | "m2ts"
            | "avi"
            | "divx"
            | "wmv"
            | "asf"
            | "mkv"
            | "mov"
            | "qt"
            | "flv"
            | "f4v"
            | "ogv"
            | "ogm"
            | "3gp"
            | "3g2"
            | "rm"
            | "rmvb"
            | "bik"
            | "smk"
            | "ivf"
            | "nut"
            | "mxf"
            | "y4m"
            | "h264"
            | "264"
            | "h265"
            | "265"
            | "hevc"
    )
}

pub fn generic_media(name: &str) -> Media {
    let e = ext(name);
    if is_generic_image_ext(&e) {
        Media::Image
    } else if is_generic_audio_ext(&e) {
        Media::Audio
    } else if is_generic_video_ext(&e) {
        Media::Video
    } else if matches!(e.as_str(), "txt" | "ini" | "csv" | "xml" | "toml" | "json" | "md" | "log" | "cfg") {
        Media::Text
    } else if matches!(e.as_str(), "exe" | "dll") {
        Media::Binary
    } else {
        Media::Unknown
    }
}

fn mtime(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 列出普通磁盘目录：目录在前、文件在后并按名称排序；遇不可读项直接报错，不静默漏文件。
fn list_dir(dir: &Path, game: Option<&Arc<dyn Game>>) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let e = e.with_context(|| dir.display().to_string())?;
        let p = e.path();
        let m = e.metadata().with_context(|| p.display().to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        let kind = if m.is_dir() {
            ItemKind::Dir
        } else if game.is_some_and(|g| g.is_archive(&p)) {
            ItemKind::Archive
        } else {
            ItemKind::File
        };
        let tag = Tag::media(if kind == ItemKind::File { generic_media(&name) } else { Media::Unknown });
        items.push(Item { name, kind, size: m.len(), count: None, time: mtime(&m), loc: Loc::Path(p), tag });
    }
    items.sort_by(|a, b| (a.kind == ItemKind::File).cmp(&(b.kind == ItemKind::File)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(items)
}

/// 单次目录列举结果：所属游戏与条目列表。
pub type Listing = (Option<Arc<dyn Game>>, Vec<Item>);

/// 列出某位置下的子项。`game` 为父栏所属游戏（向下进入时继承）；超出游戏目录范围则独立识别。
pub fn list(loc: &Loc, game: Option<Arc<dyn Game>>, settings: &crate::settings::Settings, task: &Task) -> Result<Listing> {
    list_noting(loc, game, settings, task, Hooks::NONE, None)
}

/// [`list`]，带给界面的回调（[`Hooks`]）。
pub fn list_noting(
    loc: &Loc, game: Option<Arc<dyn Game>>, settings: &crate::settings::Settings, task: &Task, hooks: Hooks<'_>, ui: crate::vfs::Interactive<'_>,
) -> Result<Listing> {
    task.check()?;
    // Keep plugin locations and recognized game archives with their owning engine.
    // Host mounts have no Game: plugin cache keys, editors and actions must not
    // be applied to their descendants.
    if crate::vfs::mounted(loc) || matches!(loc, Loc::Path(p) if p.is_file() && !game.as_ref().is_some_and(|g| g.is_archive(p))) {
        return Ok((None, crate::vfs::list(loc, task, ui)?));
    }
    match loc {
        Loc::Path(dir) => {
            let inside = game.as_ref().is_some_and(|g| dir.starts_with(g.root()));
            let ((game, below), task) = if inside { ((game, Vec::new()), task.clone()) } else { game_for(dir, task, hooks)? };
            match &game {
                Some(g) if dir.is_dir() || g.is_archive(dir) => {
                    let s = settings.engine(g.engine().id());
                    let items = g.children_task(loc, &s, &task)?;
                    Ok((game, items))
                }
                _ => {
                    let mut items = list_dir(dir, game.as_ref())?;
                    mark_games(&mut items, &below);
                    Ok((game.clone(), items))
                }
            }
        }
        Loc::Engine(_) => {
            let Some(g) = game else { anyhow::bail!("{}", tr!("这个位置不属于任何游戏", "This location belongs to no game")) };
            let s = settings.engine(g.engine().id());
            let items = g.children_task(loc, &s, task)?;
            Ok((Some(g), items))
        }
    }
}

/// 判断条目是否可直接展开列举子项（文件夹、封包、虚拟文件夹）。
pub fn is_container(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Dir | ItemKind::Archive | ItemKind::Group)
}

/// 判断条目是否为普通文件外观（单击预览）但支持双击 / Enter / → 进入浏览内嵌子文件（如含内嵌资源的 PE 容器）。
#[must_use]
pub fn is_openable_file(item: &Item) -> bool {
    item.kind == ItemKind::File && (item.loc.engine_is_container() || disk_archive(item))
}

/// Preserve ordinary file export semantics and avoid probing arbitrary files.
pub fn disk_archive(item: &Item) -> bool {
    item.kind == ItemKind::File
        && vnab_archive::archives::has_archive_suffix(&item.name)
        && matches!(&item.loc, Loc::Path(path) if vnab_archive::archives::is_candidate(path))
}

pub fn media_path(item: &Item) -> bool {
    item.kind == ItemKind::File && matches!(&item.loc, Loc::Path(path) if vnab_archive::stego::is_candidate(path))
}

/// 加载预览内容；`settings` 为对应引擎设置（游戏外使用全局设置，主要提供读取编码）。
pub fn load(loc: &Loc, game: Option<&Arc<dyn Game>>, settings: &EngineSettings, task: &Task) -> Result<Content> {
    task.check()?;
    match game {
        Some(g) => g.load(loc, settings, task),
        None => generic(loc, settings, task),
    }
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// 将解码后的 `image::Frame` 序列转为 `vnab_core::browse::Frame`，保留逐帧延迟。
fn collect_anim_frames(iter: image::Frames<'_>) -> Result<Vec<Frame>> {
    let mut out = Vec::new();
    for item in iter {
        let f = item?;
        let (num, den) = f.delay().numer_denom_ms();
        let delay_ms = if den > 0 { (f64::from(num) / f64::from(den)).round().max(1.0) as u32 } else { num };
        let buf = f.into_buffer();
        let (width, height) = buf.dimensions();
        out.push(Frame { width, height, channels: 4, pixels: buf.into_raw(), delay_ms });
    }
    Ok(out)
}

/// 解码通用图像文件（优先依据文件头魔数识别；含全量 `image` 格式、动图 GIF/WebP/APNG、PSD/PSB、KTX/KTX2 及经 FFmpeg 的 AVIF/HEIF）。
pub fn decode_standard_image(ext_lower: &str, bytes: &[u8], name: &str) -> Result<Vec<Frame>> {
    use image::AnimationDecoder as _;
    use std::io::Cursor;

    if bytes.starts_with(b"8BPS") {
        return Ok(vec![vnab_media::psd::decode_composite(bytes).with_context(|| name.to_owned())?]);
    }
    if vnab_model::texture::is_ktx(bytes) {
        let tex = vnab_model::texture::decode_ktx(bytes).with_context(|| name.to_owned())?;
        return Ok(vec![Frame { width: tex.width, height: tex.height, channels: 4, pixels: tex.rgba, delay_ms: 0 }]);
    }
    if bytes.get(4..8) == Some(b"ftyp") && matches!(bytes.get(8..12), Some(b"avif" | b"avis" | b"heic" | b"heix" | b"hevc" | b"mif1" | b"msf1")) {
        let src = MovieSource::Bytes(Arc::new(bytes.to_vec()));
        let frame = vnab_core::media::video_frame(&src, 0).with_context(|| name.to_owned())?;
        return Ok(vec![frame]);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).with_context(|| name.to_owned())?;
        let frames = collect_anim_frames(dec.into_frames()).with_context(|| name.to_owned())?;
        if !frames.is_empty() {
            return Ok(frames);
        }
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        if let Ok(dec) = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            && dec.has_animation()
        {
            let frames = collect_anim_frames(dec.into_frames()).with_context(|| name.to_owned())?;
            if !frames.is_empty() {
                return Ok(frames);
            }
        }
    } else if bytes.starts_with(b"\x89PNG\r\n\x1A\n")
        && let Ok(dec) = image::codecs::png::PngDecoder::new(Cursor::new(bytes))
        && dec.is_apng().unwrap_or(false)
        && let Ok(apng) = dec.apng()
    {
        let frames = collect_anim_frames(apng.into_frames()).with_context(|| name.to_owned())?;
        if !frames.is_empty() {
            return Ok(frames);
        }
    }
    let decoded = match image::load_from_memory(bytes) {
        Ok(i) => i,
        Err(first_err) => {
            // TGA 等少数无固定文件头魔数的标准图像格式才按扩展名尝试指定格式。
            if ext_lower == "tga" {
                image::load_from_memory_with_format(bytes, image::ImageFormat::Tga).with_context(|| name.to_owned())?
            } else {
                return Err(first_err).with_context(|| name.to_owned());
            }
        }
    };
    let img = decoded.into_rgba8();
    let (w, h) = img.dimensions();
    Ok(vec![Frame { width: w, height: h, channels: 4, pixels: img.into_raw(), delay_ms: 0 }])
}

/// 解码后的单帧 ICO/CUR 条目（含像素帧、格式说明与可选光标热点）。
pub(crate) struct DecodedIconFrame {
    pub frame: Frame,
    pub kind_tag: String,
    pub hotspot: Option<(u16, u16)>,
}

/// 解码 ICO/CUR 字节序列为全部 RGBA 帧（供通用预览与立绘查看器共用）。
pub(crate) fn decode_icon_frames(bytes: &[u8], name: &str) -> Result<(vnab_core::pe_icon::IconKind, Vec<DecodedIconFrame>)> {
    let (kind, entries) = vnab_core::pe_icon::parse_icon(bytes).with_context(|| name.to_owned())?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let (w, h, pixels, kind_tag) = match entry.payload {
            vnab_core::pe_icon::IconPayload::Rgba { width, height, bpp, pixels } => (width, height, pixels, trf!("{bpp} 位 DIB", "{bpp}-bit DIB")),
            vnab_core::pe_icon::IconPayload::Png(data) => {
                let img = image::load_from_memory_with_format(data, image::ImageFormat::Png).with_context(|| name.to_owned())?.into_rgba8();
                let (w, h) = img.dimensions();
                (w, h, img.into_raw(), "PNG".to_owned())
            }
        };
        out.push(DecodedIconFrame { frame: Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 }, kind_tag, hotspot: entry.hotspot });
    }
    Ok((kind, out))
}

fn sniff_magic_kind(b: &[u8]) -> Option<Media> {
    if b.len() < 4 {
        return None;
    }
    const ASF: [u8; 16] = [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C];
    if b.starts_with(b"\x89PNG\r\n\x1A\n")
        || b.starts_with(&[0xFF, 0xD8, 0xFF])
        || b.starts_with(b"GIF87a")
        || b.starts_with(b"GIF89a")
        || (b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP"))
        || b.starts_with(b"8BPS")
        || b.starts_with(b"DDS ")
        || b.starts_with(b"qoif")
        || b.starts_with(&[0x76, 0x2F, 0x31, 0x01])
        || b.starts_with(b"#?RADIANCE")
        || b.starts_with(b"#?RGBE")
        || b.starts_with(b"farbfeld")
        || b.starts_with(b"II\x2A\x00")
        || b.starts_with(b"MM\x00\x2A")
        || vnab_model::texture::is_ktx(b)
        || (b.starts_with(b"BM") && b.get(6..10) == Some(&[0; 4]))
        || (b.get(4..8) == Some(b"ftyp") && matches!(b.get(8..12), Some(b"avif" | b"avis" | b"heic" | b"heix" | b"mif1" | b"msf1")))
    {
        return Some(Media::Image);
    }
    if (b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE"))
        || (b.starts_with(b"FORM") && matches!(b.get(8..12), Some(b"AIFF" | b"AIFC")))
        || b.starts_with(b".snd")
        || b.starts_with(b"fLaC")
        || b.starts_with(b"ID3")
        || (b.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(b))
    {
        return Some(Media::Audio);
    }
    if (b.starts_with(b"RIFF") && b.get(8..12) == Some(b"AVI "))
        || b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || b.starts_with(b"FLV\x01")
        || b.starts_with(&[0, 0, 1, 0xBA])
        || b.starts_with(&[0, 0, 1, 0xB3])
        || b.starts_with(&ASF)
        || (b.starts_with(b"OggS") && vnab_core::media::is_ogg_video(b))
        || b.get(4..8) == Some(b"ftyp")
    {
        return Some(Media::Video);
    }
    None
}

/// 为非文本媒体 [`Content`] 自动补充通用二进制元数据探测
/// （PNG/JPEG/GIF/WebP/BMP/TGA/ICO/PSD/WAV/OGG 区块、调色板、DPI、音频循环点等）。
pub fn enrich_inspect(content: &mut Content) {
    let is_media = matches!(content.body, Body::Image(_) | Body::Layered(_) | Body::Animation { .. } | Body::Audio(_) | Body::Video(_) | Body::Info(_));
    if !is_media {
        return;
    }
    if !content.bytes.is_empty()
        && let Some(rep) = vnab_media::inspect::inspect_bytes(&content.name, &content.bytes)
    {
        content.merge_inspect(rep);
    }
    if let Body::Audio(ref a) = content.body
        && let Some((s0, s1)) = a.loop_range
    {
        let has_loop = content.inspect.as_ref().is_some_and(|r| r.markers.iter().any(|m| m.kind == vnab_core::inspect::MarkerKind::Loop));
        if !has_loop {
            let mut rep = vnab_core::inspect::InspectReport::default();
            let rate = f64::from(a.rate.max(1));
            rep.markers.push(vnab_core::inspect::TimelineMarker {
                label: tr!("循环区间", "Loop range").to_owned(),
                start_sec: s0 as f64 / rate,
                end_sec: Some(s1 as f64 / rate),
                start_sample: Some(s0),
                end_sample: Some(s1),
                kind: vnab_core::inspect::MarkerKind::Loop,
            });
            content.merge_inspect(rep);
        }
    }
}

/// 游戏目录之外文件的通用预览：优先识别标准图像/音频/视频，其次按文本解析，否则回退十六进制。
fn generic(loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
    let name = loc.file_name();
    let e = ext(&name);
    let build_video_file = |p: &Path, tag: String| -> Result<Content> {
        let size = std::fs::metadata(p).with_context(|| p.display().to_string())?.len();
        let src = MovieSource::File(p.to_path_buf());
        let mut info = format!("{tag} · {}", crate::theme::human_size(size));
        let mut notes = Vec::new();
        let mut inspect = None;
        match vnab_core::media::probe_video(&src) {
            Ok(vi) => {
                let mut extra = Vec::new();
                if vi.width > 0 && vi.height > 0 {
                    extra.push(format!("{}×{}", vi.width, vi.height));
                }
                if vi.fps > 0.0 {
                    extra.push(format!("{:.2} fps", vi.fps));
                }
                if vi.seconds > 0.0 {
                    extra.push(format!("{:.1} s", vi.seconds));
                }
                if !extra.is_empty() {
                    info = format!("{tag} · {} · {}", extra.join(" · "), crate::theme::human_size(size));
                }
                if let Some(probe) = vi.detail {
                    let rep = probe.to_inspect(vi.width, vi.height, vi.fps, vi.seconds);
                    if !rep.is_empty() {
                        inspect = Some(Box::new(rep));
                    }
                }
            }
            Err(err) => {
                notes.push(trf!("视频流探测失败：{err:#}", "Video probe failed: {err:#}"));
            }
        }
        Ok(Content {
            key: loc.key(),
            name: name.clone(),
            bytes: Arc::new(Vec::new()),
            info,
            notes,
            body: Body::Video(src),
            edit: None,
            merged: None,
            diff: None,
            inspect,
        })
    };
    // 磁盘大视频先只读文件头嗅探魔数（避免整片读入内存），不盲信扩展名。
    if let Loc::Path(p) = loc {
        let mut head = [0u8; 4096];
        if let Ok(mut f) = std::fs::File::open(p) {
            use std::io::Read as _;
            if let Ok(n) = f.read(&mut head)
                && sniff_magic_kind(&head[..n]) == Some(Media::Video)
            {
                let tag = if e.is_empty() { tr!("影片", "VIDEO").to_owned() } else { e.to_uppercase() };
                return build_video_file(p, tag);
            }
        }
    }
    let bytes = Arc::new(crate::vfs::read(loc, task)?);
    let mut edit = None;
    let mut notes = Vec::new();
    let mut inspect = None;

    // 严格先按文件头魔数嗅探；仅对无魔数的 TGA 等格式按扩展名补识别。
    let sniffed = sniff_magic_kind(&bytes)
        .or_else(|| (vnab_core::pe_icon::detect_icon(&bytes).is_some() || e == "tga").then_some(Media::Image))
        .or_else(|| (is_generic_audio_ext(&e) && bytes.len() >= 4 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0).then_some(Media::Audio));

    let (info, body) = if vnab_core::pe_icon::detect_icon(&bytes).is_some() {
        let (kind, decoded) = decode_icon_frames(&bytes, &name)?;
        let tag = match kind {
            vnab_core::pe_icon::IconKind::Ico => "ICO",
            vnab_core::pe_icon::IconKind::Cur => "CUR",
        };
        let mut frames = Vec::with_capacity(decoded.len());
        let mut dims = Vec::with_capacity(decoded.len());
        for (idx, entry) in decoded.into_iter().enumerate() {
            let (w, h) = (entry.frame.width, entry.frame.height);
            dims.push(format!("{w}×{h}"));
            let detail = match entry.hotspot {
                Some((hx, hy)) => trf!("{w}×{h} · {} · 热点 ({hx}, {hy})", "{w}×{h} · {} · hotspot ({hx}, {hy})", entry.kind_tag),
                None => format!("{w}×{h} · {}", entry.kind_tag),
            };
            notes.push(trf!("第 {} 帧：{detail}", "Frame {}: {detail}", idx + 1));
            frames.push(entry.frame);
        }
        let summary = if frames.len() > 1 {
            format!("{tag} · {} · {}", dims.join(tr!("、", ", ")), vnab_core::log::items(frames.len(), "张", "images"))
        } else {
            format!("{tag} · {}", dims.first().cloned().unwrap_or_default())
        };
        (summary, Body::Image(frames))
    } else if sniffed == Some(Media::Image) {
        let frames = decode_standard_image(&e, &bytes, &name)?;
        let (w, h) = frames.first().map_or((0, 0), |f| (f.width, f.height));
        let tag = if e.is_empty() { tr!("图片", "IMAGE").to_owned() } else { e.to_uppercase() };
        let info = if frames.len() > 1 {
            format!("{tag} · {w}×{h} · {}", vnab_core::log::items(frames.len(), "帧", "frames"))
        } else {
            format!("{tag} · {w}×{h}")
        };
        (info, Body::Image(frames))
    } else if sniffed == Some(Media::Audio) {
        let (a, fmt, rep) = vnab_media::audio::decode_any_with_inspect(&bytes).with_context(|| name.clone())?;
        if !rep.is_empty() {
            inspect = Some(Box::new(rep));
        }
        (format!("{fmt} · {} Hz · {:.1} s", a.rate, a.seconds()), Body::Audio(Arc::new(a)))
    } else if sniffed == Some(Media::Video) {
        if let Loc::Path(p) = loc {
            let tag = if e.is_empty() { tr!("影片", "VIDEO").to_owned() } else { e.to_uppercase() };
            return build_video_file(p, tag);
        }
        let src = MovieSource::Bytes(bytes.clone());
        let tag = if e.is_empty() { tr!("影片", "VIDEO").to_owned() } else { e.to_uppercase() };
        let info = format!("{tag} · {}", crate::theme::human_size(bytes.len() as u64));
        (info, Body::Video(src))
    } else {
        let read = match setting_str(settings, "read_encoding", "") {
            "" => None,
            s => Some(Codepage::parse(s).context(tr!("设置中的读取编码未知", "Unknown read encoding in settings"))?),
        };
        match text_of(&bytes, read) {
            Text::Text { text, encoding } => {
                // 游戏目录外的纯 UTF-8 文本支持就地编辑，保存目标即原文件本身。
                if encoding == Codepage::Utf8.name()
                    && let Loc::Path(p) = loc
                {
                    edit = Some(Edit { saved: p.clone(), kind: "text".into(), game: None });
                }
                let size = crate::theme::human_size(bytes.len() as u64);
                (format!("{size} · {encoding}"), Body::text(text.lines().map(str::to_owned).collect(), None))
            }
            Text::Binary(why) => {
                notes.extend(why);
                (format!("{} · {}", tr!("二进制", "binary"), crate::theme::human_size(bytes.len() as u64)), Body::Info(Vec::new()))
            }
        }
    };
    let mut content = Content { key: loc.key(), name, bytes, info, notes, body, edit, merged: None, diff: None, inspect };
    enrich_inspect(&mut content);
    Ok(content)
}

/// 检查字符串不含除 Tab、换行符与 DOS EOF（0x1A）之外的控制字符。
fn printable(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t' | '\u{1a}'))
}

/// 游戏外文件的文本/二进制探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    /// 成功解码的文本及其编码名（如 `UTF-8 BOM` 或 [`Codepage`] 名称）。
    Text { text: String, encoding: String },
    /// 回退十六进制显示；附带未按文本读取的原因（`None` 表示不匹配任何候选编码）。
    Binary(Option<String>),
}

/// 无 BOM 文本的默认候选探测编码集合。
const CANDIDATES: [Codepage; 3] = [Codepage::Utf8, Codepage::Cp932, Codepage::Gbk];

/// 对数 MB 大缓冲做整段文本解码前先行预检的前缀长度。
const TEXT_PREFIX_LEN: usize = 64 * 1024;

/// 对大于 64 KiB 的大缓冲做快速拒绝预检，避免整段严格解码开销。
fn prefix_could_be_text(b: &[u8], cp: Codepage) -> bool {
    if b.len() <= TEXT_PREFIX_LEN {
        return true;
    }
    let head = &b[..TEXT_PREFIX_LEN];
    if matches!(cp, Codepage::Utf16Le | Codepage::Utf16Be) {
        if !b.len().is_multiple_of(2) {
            return false;
        }
        let mut cut = TEXT_PREFIX_LEN;
        if cut >= 2 {
            let last =
                if cp == Codepage::Utf16Be { u16::from_be_bytes([head[cut - 2], head[cut - 1]]) } else { u16::from_le_bytes([head[cut - 2], head[cut - 1]]) };
            if (0xD800..=0xDBFF).contains(&last) {
                cut -= 2;
            }
        }
        return vnab_core::encoding::strict(&head[..cut], cp).is_some_and(|t| printable(&t));
    }
    if cp == Codepage::Iso2022Jp {
        return !head.contains(&0);
    }
    // 对 ASCII 超集编码（UTF-8、CP932、GBK 等），除 \r/\n/\t/0x1A 外小于 0x20 的字节以及 0x7F
    // 绝不可能是合法尾字节，必然无法通过 `printable` 检查。
    if head.iter().any(|&c| (c < 0x20 && !matches!(c, b'\r' | b'\n' | b'\t' | 0x1A)) || c == 0x7F) {
        return false;
    }
    // 在 UTF-8 / Shift-JIS / GBK / EUC / Big5 中，任意 < 0x40 的字节既非多字节首字节也非尾字节。
    let search_from = TEXT_PREFIX_LEN.saturating_sub(1024);
    if let Some(rel) = head[search_from..].iter().rposition(|&c| c < 0x40) {
        let cut = search_from + rel + 1;
        return vnab_core::encoding::strict(&head[..cut], cp).is_some_and(|t| printable(&t));
    }
    // 边界附近未出现 ASCII 分隔字节时，最多回退 3 字节尝试截断在字符边界上。
    (0..=3).any(|back| {
        let cut = TEXT_PREFIX_LEN.saturating_sub(back);
        vnab_core::encoding::strict(&head[..cut], cp).is_some_and(|t| printable(&t))
    })
}

fn strict_printable(b: &[u8], cp: Codepage) -> Option<String> {
    if !prefix_could_be_text(b, cp) {
        return None;
    }
    vnab_core::encoding::strict(b, cp).filter(|t| printable(t))
}

/// 严格解码文本不做猜测：有 BOM 按 BOM 解码；否则逐一严格尝试候选编码且要求不含控制字符。
/// 唯一匹配或全部结果一致（纯 ASCII）时直接采用；多个编码结果不同则采用设置中的读取编码（若命中）；
/// 候选均失败时再严格尝试读取编码；其余情况回退十六进制并给出原因。
pub fn text_of(b: &[u8], read: Option<Codepage>) -> Text {
    let ok = |text: String, encoding: &str| Text::Text { text, encoding: encoding.to_owned() };
    if let Some(rest) = b.strip_prefix(b"\xFF\xFE") {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        return match String::from_utf16(&units) {
            Ok(s) if rest.len() % 2 == 0 && printable(&s) => ok(s, "UTF-16LE"),
            _ => Text::Binary(Some(tr!("有 UTF-16LE 的 BOM，内容不是合法的 UTF-16LE", "Has a UTF-16LE BOM but is not valid UTF-16LE").to_owned())),
        };
    }
    if let Some(rest) = b.strip_prefix(b"\xEF\xBB\xBF") {
        return match std::str::from_utf8(rest) {
            Ok(s) if printable(s) => ok(s.to_owned(), "UTF-8 BOM"),
            _ => Text::Binary(Some(tr!("有 UTF-8 的 BOM，内容不是合法的 UTF-8", "Has a UTF-8 BOM but is not valid UTF-8").to_owned())),
        };
    }
    let has_bin_ctrl = b.len() > TEXT_PREFIX_LEN && b[..TEXT_PREFIX_LEN].iter().any(|&c| (c < 0x20 && !matches!(c, b'\r' | b'\n' | b'\t' | 0x1A)) || c == 0x7F);
    let fits: Vec<(Codepage, String)> =
        if has_bin_ctrl { Vec::new() } else { CANDIDATES.iter().filter_map(|cp| strict_printable(b, *cp).map(|t| (*cp, t))).collect() };
    let names = |l: &[(Codepage, String)]| l.iter().map(|x| x.0.name()).collect::<Vec<_>>().join("、");
    match fits.as_slice() {
        [(cp, t)] => return ok(t.clone(), cp.name()),
        [(cp, t), rest @ ..] if rest.iter().all(|x| x.1 == *t) => return ok(t.clone(), cp.name()),
        _ => {}
    }
    if let Some(cp) = read {
        match fits.iter().find(|x| x.0 == cp) {
            Some((_, t)) => return ok(t.clone(), cp.name()),
            None if fits.is_empty() => {
                if let Some(t) = strict_printable(b, cp) {
                    return ok(t, cp.name());
                }
            }
            None => {}
        }
    }
    if fits.is_empty() {
        return match read {
            Some(cp) => Text::Binary(Some(trf!("按设置的读取编码 {} 也解不开", "Does not decode with the chosen read encoding {} either", cp.name()))),
            None => Text::Binary(None),
        };
    }
    Text::Binary(Some(trf!(
        "按 {} 都能读成文本、读出来不一样；在设置里选读取编码",
        "Reads as different text in {}; choose the read encoding in the settings",
        names(&fits)
    )))
}

/// 格式化第 `row` 行十六进制转储（每行 16 字节）。
pub fn hex_row(b: &[u8], row: usize) -> String {
    use std::fmt::Write as _;
    let start = row * 16;
    let chunk = b.get(start..(start + 16).min(b.len())).unwrap_or_default();
    let mut s = String::with_capacity(78);
    let _ = write!(s, "{start:08X}  ");
    for i in 0..16 {
        match chunk.get(i) {
            Some(x) => {
                let _ = write!(s, "{x:02X} ");
            }
            None => s.push_str("   "),
        }
        if i == 7 {
            s.push(' ');
        }
    }
    s.push(' ');
    for &c in chunk {
        s.push(if c.is_ascii_graphic() || c == b' ' { c as char } else { '.' });
    }
    s
}

/// 将文件名净化为 Windows 安全名称：非法字符替换为 `_`（由此引发的同名冲突由 [`Written`] 捕获）。
fn host_name(name: &str) -> String {
    name.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control() { '_' } else { c }).collect()
}

/// 计算条目的相对输出路径：封包内部分隔符映射为子目录，拒绝 `.` / `..` 路径穿越。
fn rel_path(name: &str) -> Result<PathBuf> {
    let parts: Vec<&str> = name.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
    ensure!(!parts.iter().any(|s| *s == "." || *s == ".."), "{}", trf!("名字 {name} 里有 . 或 ..", "The name {name} contains . or .."));
    Ok(parts.into_iter().map(host_name).collect())
}

/// 记录单次导出已写入路径（按 Windows 大小写不敏感判重）：两项落到同一目标路径时报错而非静默覆盖。
#[derive(Default)]
pub struct Written(Mutex<HashSet<String>>);

impl Written {
    fn claim(&self, p: &Path) -> Result<()> {
        let key = p.to_string_lossy().to_lowercase();
        let fresh = self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(key);
        ensure!(
            fresh,
            "{}",
            trf!("{} 已经被这次导出的另一项写过了（名字撞了）", "{} was already written by another item of this export (names collide)", p.display())
        );
        Ok(())
    }
}

/// 列表项单选 / 批量导出目标格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportTarget {
    /// 原始存储字节（原文件）。
    Original,
    /// 默认通用格式转换（图片→PNG、文本→UTF-8 TXT、音频→WAV、视频→MP4）。
    DefaultConverted,
    /// 常规音频转码格式（WAV / FLAC / MP3 / M4A / OGG）。
    Audio(vnab_media::transcode::AudioFormat),
    /// 常规视频转码格式（MP4 / MKV）。
    Video(vnab_media::transcode::VideoFormat),
}

impl ExportTarget {
    #[must_use]
    pub const fn is_original(self) -> bool {
        matches!(self, Self::Original)
    }

    /// 另存为对话框的建议扩展名（空串 = 保持原扩展名）。
    #[must_use]
    pub const fn extension_for(self, media: Media) -> &'static str {
        match self {
            Self::Original => "",
            Self::Audio(fmt) => fmt.extension(),
            Self::Video(fmt) => fmt.extension(),
            Self::DefaultConverted => match media {
                Media::Image => "png",
                Media::Audio => "wav",
                Media::Video => "mp4",
                Media::Text => "txt",
                _ => "",
            },
        }
    }
}

/// 返回内容 `c` 转换导出时的目标扩展名（`png`/`wav`/`mp4`/`txt` 等；空串表示导出原始字节）。
#[must_use]
pub fn converted_ext(c: &Content, target: ExportTarget) -> &'static str {
    match (target, &c.body) {
        (ExportTarget::Original, _) => "",
        (ExportTarget::Audio(fmt), Body::Audio(_)) => fmt.extension(),
        (ExportTarget::Video(fmt), Body::Video(_)) => fmt.extension(),
        (_, Body::Image(f) | Body::Animation { frames: f, .. }) if !f.is_empty() => "png",
        (_, Body::Layered(_)) => "png",
        (_, Body::Audio(_)) => "wav",
        (_, Body::Video(_)) => "mp4",
        (_, Body::Text { .. }) => "txt",
        _ => "",
    }
}

/// 在 `path` 末尾拼接 `suffix`（保留文件名中原有的所有点号）。
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// 将单个转换结果写入 `base` + 目标扩展名（动画多帧附加 `_NNN`）；无可转换格式时按原始字节写至 `base`。
fn convert_to(c: &Content, loc: &Loc, base: &Path, target: ExportTarget, written: &Written, task: &Task) -> Result<Vec<PathBuf>> {
    use vnab_media::transcode::{AudioFormat, VideoAudioChoice, VideoFormat};

    let mut out = Vec::new();
    match (target, &c.body) {
        (ExportTarget::Audio(fmt), Body::Audio(a)) => {
            let p = suffixed(base, &format!(".{}", fmt.extension()));
            written.claim(&p)?;
            vnab_media::transcode::encode_audio_to_path(a, fmt, &p, task)?;
            out.push(p);
        }
        (ExportTarget::Audio(_), _) => bail!(tr!("这个文件不是声音，无法转码为音频格式", "This file is not audio and cannot be transcoded to an audio format")),
        (ExportTarget::Video(fmt), Body::Video(src)) => {
            let p = suffixed(base, &format!(".{}", fmt.extension()));
            written.claim(&p)?;
            vnab_media::transcode::transcode_video_to_path(src, fmt, VideoAudioChoice::Container(None), &p, task)?;
            out.push(p);
        }
        (ExportTarget::Video(_), _) => {
            bail!(tr!("这个文件不是影片，无法转码为视频格式", "This file is not a video and cannot be transcoded to a video format"))
        }
        // 分层图是文件里写的显示状态的合成图。
        (_, Body::Image(_) | Body::Animation { .. } | Body::Layered(_)) if c.body.frames().is_some_and(|f| !f.is_empty()) => {
            let frames = c.body.frames().unwrap_or_default();
            for (i, f) in frames.iter().enumerate() {
                let p = if frames.len() == 1 { suffixed(base, ".png") } else { suffixed(base, &format!("_{i:04}.png")) };
                written.claim(&p)?;
                let img = image::RgbaImage::from_raw(f.width, f.height, f.to_rgba()?).context(tr!("图像帧尺寸无效", "Invalid frame size"))?;
                let mut buf = std::io::Cursor::new(Vec::new());
                img.write_to(&mut buf, image::ImageFormat::Png)?;
                vnab_core::fsx::write(&p, buf.get_ref())?;
                out.push(p);
            }
        }
        (_, Body::Audio(a)) => {
            let p = suffixed(base, ".wav");
            written.claim(&p)?;
            vnab_media::transcode::encode_audio_to_path(a, AudioFormat::Wav, &p, task)?;
            out.push(p);
        }
        (_, Body::Video(src)) => {
            let p = suffixed(base, ".mp4");
            written.claim(&p)?;
            vnab_media::transcode::transcode_video_to_path(src, VideoFormat::Mp4, VideoAudioChoice::Container(None), &p, task)?;
            out.push(p);
        }
        (_, Body::Text { lines, .. }) => {
            let p = suffixed(base, ".txt");
            written.claim(&p)?;
            // 写入带 BOM 的 UTF-8，确保 Windows 工具正确识别编码。
            let mut text = b"\xEF\xBB\xBF".to_vec();
            text.extend_from_slice(lines.join("\r\n").as_bytes());
            vnab_core::fsx::write(&p, &text)?;
            out.push(p);
        }
        _ => out.push(write_original(loc, base, written)?),
    }
    Ok(out)
}

/// 将位置的原始字节写入 `path`：直接从位置本身读取而非预览对象（视频预览不保留整文件字节）。
fn write_original(loc: &Loc, path: &Path, written: &Written) -> Result<PathBuf> {
    written.claim(path)?;
    vnab_core::fsx::write(path, &loc.read()?)?;
    Ok(path.to_path_buf())
}

/// 导出单个文件到另存为对话框所选路径：支持原始字节或转换导出（动画帧在扩展名前附加 `_NNN`）。
pub fn export_as(c: &Content, loc: &Loc, path: &Path, target: ExportTarget, task: &Task) -> Result<Vec<PathBuf>> {
    let written = Written::default();
    if target.is_original() {
        return Ok(vec![write_original(loc, path, &written)?]);
    }
    let ext = converted_ext(c, target);
    if ext.is_empty() && matches!(target, ExportTarget::DefaultConverted) {
        return Ok(vec![write_original(loc, path, &written)?]);
    }
    // 对话框已预填 `<name>.<ext>`；保留用户输入，仅当缺少目标扩展名时自动补齐。
    let typed = !ext.is_empty() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext));
    let base = if typed { path.with_extension("") } else { path.to_path_buf() };
    convert_to(c, loc, &base, target, &written, task)
}

/// 获取加载预览所需的设置：游戏内取对应引擎设置，游戏外取全局设置（读写编码）。
fn settings_for(game: Option<&Arc<dyn Game>>, settings: &crate::settings::Settings) -> EngineSettings {
    game.map_or_else(|| settings.global(), |g| settings.engine(g.engine().id()))
}

/// 加载单个条目并导出至 `path`（单文件另存为）。
pub fn export_one(
    item: &Item, game: Option<&Arc<dyn Game>>, settings: &crate::settings::Settings, path: &Path, target: ExportTarget, task: &Task,
) -> Result<Vec<PathBuf>> {
    let c = load(&item.loc, game, &settings_for(game, settings), task)?;
    let out = export_as(&c, &item.loc, path, target, task)?;
    for p in &out {
        let work = game.map(|g| g.work());
        let bases: Vec<&Path> = work.as_deref().into_iter().chain(game.map(|g| g.root())).collect();
        task.put(Line::ok(Cat::Export, "").to(p, &bases));
    }
    Ok(out)
}

/// 虚拟文件夹下全部条目的展平结果，用于分组封包内的跨层筛选。
#[derive(Default)]
pub struct Deep {
    /// 文件（及当前层非虚拟文件夹项）与通向它们的虚拟文件夹链。
    pub files: Vec<(Item, Vec<Item>)>,
    /// 按位置键索引的各虚拟文件夹子项缓存。
    pub children: HashMap<String, Vec<Item>>,
}

/// 递归展开 `items` 中的全部虚拟文件夹（[`ItemKind::Group`]）。
pub fn deep(items: &[Item], game: Option<Arc<dyn Game>>, settings: &crate::settings::Settings, task: &Task) -> Result<Deep> {
    let mut d = Deep::default();
    d.files.extend(items.iter().filter(|i| i.kind != ItemKind::Group).map(|i| (i.clone(), Vec::new())));
    let mut stack: Vec<(Item, Vec<Item>)> = items.iter().rev().filter(|i| i.kind == ItemKind::Group).map(|i| (i.clone(), vec![i.clone()])).collect();
    while let Some((g, chain)) = stack.pop() {
        task.check()?;
        let (_, children) = list(&g.loc, game.clone(), settings, task)?;
        for c in &children {
            if c.kind == ItemKind::Group {
                let mut ch = chain.clone();
                ch.push(c.clone());
                stack.push((c.clone(), ch));
            } else {
                d.files.push((c.clone(), chain.clone()));
            }
        }
        d.children.insert(g.loc.key(), children);
    }
    Ok(d)
}

/// 编码 32 位浮点 WAV：委托 `vnab_media::audio::encode_wav_f32`，原样保留采样数据与 `smpl` 循环点。
#[cfg(test)]
fn wav(a: &vnab_core::browse::Audio) -> Result<Vec<u8>> {
    vnab_media::audio::encode_wav_f32(a)
}

/// 递归导出 `items` 下的全部内容（原始或转换）；单项失败不中断其余项，若存在失败则在任务结束时报错。
pub fn export_tree(
    items: Vec<Item>, game: Option<Arc<dyn Game>>, settings: &crate::settings::Settings, dir: &Path, target: ExportTarget, task: &Task,
) -> Result<usize> {
    let mut stack: Vec<(Item, PathBuf)> = items.into_iter().map(|i| (i, dir.to_path_buf())).collect();
    let mut done = 0usize;
    let written = Written::default();
    let converted = !target.is_original();
    task.stage(tr!("导出", "Export"), stack.len() as u64);
    while let Some((item, out)) = stack.pop() {
        task.check()?;
        if is_container(&item) {
            let r = task.each(&item.name, || {
                // 虚拟文件夹仅用于浏览分组：导出时按封包自身目录结构落盘，不额外嵌套虚拟目录。
                let sub = if item.kind == ItemKind::Group { out.clone() } else { out.join(rel_path(&item.name)?) };
                list(&item.loc, game.clone(), settings, task).map(|l| (sub, l.1))
            });
            if let Some((sub, children)) = r? {
                task.add_total(children.len() as u64);
                stack.extend(children.into_iter().map(|c| (c, sub.clone())));
            }
        } else {
            let es = settings_for(game.as_ref(), settings);
            let r = task.each(&item.name, || {
                // 仅取目标目录内的文件名（目录层级已反映在 `out` 中）；别名展示项做原始导出时保留原始存储名。
                let name = match item.loc.raw_name() {
                    raw if !converted && raw != item.loc.file_name() => raw,
                    _ => item.name.clone(),
                };
                let path = out.join(rel_path(&name)?);
                if converted {
                    let c = load(&item.loc, game.as_ref(), &es, task)?;
                    // 批量导出按子任务或静默进度执行，避免子阶段覆盖总文件计数进度条。
                    let sub_task = Task::silent();
                    task.check()?;
                    convert_to(&c, &item.loc, &path, target, &written, &sub_task).map(|_| ())
                } else {
                    write_original(&item.loc, &path, &written).map(|_| ())
                }
            })?;
            if r.is_some() {
                done += 1;
            }
        }
        task.advance(1);
    }
    task.end(Line::ok(Cat::Export, vnab_core::log::items(done, "文件", "files")));
    task.summary()?;
    Ok(done)
}

/// 记录加载文本每行末尾的换行符（若末尾无换行则最后一项为 `""`），供就地编辑保存时原样写回。
pub fn line_breaks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (line_end, brk) = match rest.find('\n') {
            Some(i) if rest[..i].ends_with('\r') => (i - 1, "\r\n"),
            Some(i) => (i, "\n"),
            None => (rest.len(), ""),
        };
        out.push(brk.to_owned());
        rest = &rest[(line_end + brk.len()).min(rest.len())..];
    }
    out
}

/// 拼接就地保存文本：保留行沿用各自原换行符，新增行继承前一行换行符（首行新增则取原首行），末行保持原文件结尾习惯。
/// `breaks` 来自加载时的 [`line_breaks`]，`origin` 标明每行对应的原始行号。
pub fn join_in_place(lines: &[String], origin: &[Option<usize>], breaks: &[String]) -> Result<String> {
    let last = breaks.last().cloned().unwrap_or_default();
    let mut out = String::new();
    let mut prev: Option<String> = None;
    for (i, l) in lines.iter().enumerate() {
        out.push_str(l);
        if i + 1 == lines.len() {
            out.push_str(&last);
            break;
        }
        let own = origin.get(i).copied().flatten().and_then(|o| breaks.get(o)).filter(|b| !b.is_empty()).cloned();
        let brk = match own.or_else(|| prev.clone()).or_else(|| breaks.iter().find(|b| !b.is_empty()).cloned()) {
            Some(b) => b,
            None => bail!(
                "{}",
                tr!("原文只有一行、没有换行，加出来的行不知道用什么换行", "The file has one line and no break; inserted lines have no break to follow")
            ),
        };
        out.push_str(&brk);
        prev = Some(brk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 读取（打开游戏）：同一个游戏只做一份，后来的等同一份、拿到同一个任务；切到别处（等的一方不要了）不停，
    /// 结果照样给出；只有那个任务被取消（点停止）才停；做完了再来是新的一份（结果由调用者缓存）。
    #[test]
    fn loads_are_shared_and_stop_only_on_cancel() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        let loads: Arc<Loads<u32>> = Arc::new(Loads::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let key = PathBuf::from("G:/game");
        let first = Task::silent();
        // 第一份：等放行才做完。
        let (l, r, k, t) = (loads.clone(), runs.clone(), key.clone(), first.clone());
        let a = std::thread::spawn(move || {
            l.run(&k, &t, &|_| {}, |_| {
                r.fetch_add(1, Ordering::SeqCst);
                go_rx.recv().unwrap();
                Ok(7)
            })
        });
        while loads.map.lock().unwrap().is_empty() {
            std::thread::yield_now();
        }
        // 第二个来的：等同一份，拿到的是第一份的任务；自己的任务不用。
        let (l, k) = (loads.clone(), key.clone());
        let (seen_tx, seen_rx) = mpsc::channel::<Task>();
        let b = std::thread::spawn(move || {
            let mine = Task::silent();
            l.run(&k, &mine, &|t| seen_tx.send(t.clone()).unwrap(), |_| Ok(99))
        });
        let shared = seen_rx.recv().unwrap();
        assert!(!shared.is_cancelled());
        go_tx.send(()).unwrap();
        assert_eq!(a.join().unwrap().unwrap(), 7);
        assert_eq!(b.join().unwrap().unwrap(), 7, "等的一方拿到同一份结果");
        assert_eq!(runs.load(Ordering::SeqCst), 1, "同一个游戏不重复做");
        assert!(loads.map.lock().unwrap().is_empty());
        // 点停止：那一份停下，等它的也得到“取消”。
        let (l, k) = (loads.clone(), key.clone());
        let stop = Task::silent();
        let s2 = stop.clone();
        let c = std::thread::spawn(move || {
            l.run(&k, &s2, &|_| {}, |t| {
                loop {
                    t.check()?;
                    std::thread::yield_now();
                }
            })
        });
        while loads.map.lock().unwrap().is_empty() {
            std::thread::yield_now();
        }
        let (l, k) = (loads.clone(), key.clone());
        let (j_tx, j_rx) = mpsc::channel::<()>();
        let d = std::thread::spawn(move || l.run(&k, &Task::silent(), &|_| j_tx.send(()).unwrap(), |_| Ok(1)));
        j_rx.recv().unwrap();
        stop.cancel();
        assert!(c.join().unwrap().is_err());
        assert!(d.join().unwrap().is_err_and(|e| vnab_core::task::is_cancelled(&e)));
        // 关窗口：全部停下。
        let (l, k) = (loads.clone(), key);
        let e = std::thread::spawn(move || {
            l.run(&k, &Task::silent(), &|_| {}, |t| {
                loop {
                    t.check()?;
                    std::thread::yield_now();
                }
            })
        });
        while loads.map.lock().unwrap().is_empty() {
            std::thread::yield_now();
        }
        loads.cancel_all();
        assert!(e.join().unwrap().is_err());
    }

    /// 同一块盘上一次一个：第二个等第一个放开；取消了不等。
    #[test]
    fn one_open_per_disk() {
        let a = disk_turn(Path::new("Q:/x"), &Task::silent()).unwrap();
        let t = Task::silent();
        t.cancel();
        assert!(disk_turn(Path::new("q:/y"), &t).is_err(), "同一块盘（盘符不分大小写）在用：取消了就不等");
        let other = disk_turn(Path::new("R:/z"), &Task::silent()).unwrap();
        drop(a);
        assert!(disk_turn(Path::new("Q:/y"), &Task::silent()).is_ok());
        drop(other);
    }

    #[test]
    fn hex_and_names() {
        let row = hex_row(b"AB", 0);
        assert!(row.starts_with("00000000  41 42 ") && row.ends_with("  AB"), "{row}");
        assert_eq!(rel_path(r"bgm.arc\a:b.ogg").unwrap(), PathBuf::from("bgm.arc").join("a_b.ogg"));
        assert!(rel_path("../x").is_err());
        assert_eq!(suffixed(Path::new(r"out\a.b"), ".png"), PathBuf::from(r"out\a.b.png"));
        // 同一次导出里撞名（不分大小写）：第二个报错。
        let w = Written::default();
        w.claim(Path::new(r"out\a.png")).unwrap();
        assert!(w.claim(Path::new(r"OUT\A.PNG")).is_err());
    }

    #[test]
    fn text_without_guessing() {
        assert_eq!(text_of(b"\x00\x01", None), Text::Binary(None));
        assert_eq!(text_of("\u{feff}abc".as_bytes(), None), Text::Text { text: "abc".into(), encoding: "UTF-8 BOM".into() });
        assert!(matches!(text_of(b"\xEF\xBB\xBF\xFF", None), Text::Binary(Some(_))));
        // ASCII：几种都一样。
        assert_eq!(text_of(b"plain\r\nascii\t", None), Text::Text { text: "plain\r\nascii\t".into(), encoding: "utf-8".into() });
        // 只有一种解得开：用它。
        let zh = "你好，世界。今天天气很好，我们去公园散步吧。";
        let (gbk, _, _) = encoding_rs::GBK.encode(zh);
        let ja = "こんにちは、世界。今日はいい天気ですね。";
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode(ja);
        for (b, t) in [(&gbk[..], zh), (&sjis[..], ja)] {
            match text_of(b, None) {
                Text::Text { text, .. } => assert_eq!(text, t),
                Text::Binary(why) => {
                    // 几种都能解开：不猜，要设置里选；选了就照选的。
                    assert!(why.is_some());
                    let cp = if t == zh { Codepage::Gbk } else { Codepage::Cp932 };
                    assert_eq!(text_of(b, Some(cp)), Text::Text { text: t.to_owned(), encoding: cp.name().to_owned() });
                }
            }
        }
        // 两种都能解开时（“あ”在 GBK 里也是合法的字）：没选就只给十六进制，选了照选的。
        let (both, _, _) = encoding_rs::SHIFT_JIS.encode("あい");
        if vnab_core::encoding::strict(&both, Codepage::Gbk).is_some() {
            assert!(matches!(text_of(&both, None), Text::Binary(Some(_))));
            assert_eq!(text_of(&both, Some(Codepage::Cp932)), Text::Text { text: "あい".into(), encoding: "cp932".into() });
        }
    }

    #[test]
    fn in_place_breaks() {
        let lf = "a\nb\nc";
        let breaks = line_breaks(lf);
        let lines: Vec<String> = lf.lines().map(str::to_owned).collect();
        let origin: Vec<Option<usize>> = (0..3).map(Some).collect();
        assert_eq!(join_in_place(&lines, &origin, &breaks).unwrap(), lf);
        // 改一行、插一行：换行照原样，末尾没有换行的还是没有。
        let edited = vec!["a".to_owned(), "x".to_owned(), "B".to_owned(), "c".to_owned()];
        assert_eq!(join_in_place(&edited, &[Some(0), None, Some(1), Some(2)], &breaks).unwrap(), "a\nx\nB\nc");
        let mixed = "a\r\nb\n";
        let breaks = line_breaks(mixed);
        assert_eq!(breaks, ["\r\n", "\n"]);
        assert_eq!(join_in_place(&["a".into(), "b".into()], &[Some(0), Some(1)], &breaks).unwrap(), mixed);
        // 删到只剩最后一行以外的：最后一行照原来的结尾。
        assert_eq!(join_in_place(&["a".into()], &[Some(0)], &breaks).unwrap(), "a\n");
        assert!(join_in_place(&["a".into(), "b".into()], &[Some(0), None], &line_breaks("a")).is_err());
    }

    #[test]
    fn wav_keeps_samples() {
        let a = vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.25, -1.5, 0.5, 0.0], vec![0.0, 0.125, -0.25, 0.75]], loop_range: Some((1, 4)) };
        let b = wav(&a).unwrap();
        let (back, fmt) = vnab_media::audio::decode_wav(&b).unwrap();
        assert!(fmt.contains("32"));
        assert_eq!(back.channels, a.channels);
        assert_eq!(back.loop_range, Some((1, 4)), "WAV export must preserve smpl loop points");
        let uneven = vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.0; 2], vec![0.0]], loop_range: None };
        assert!(wav(&uneven).is_err());
    }

    #[test]
    fn utf8_text_outside_games_is_editable_and_exports_from_the_file() {
        let dir = std::env::temp_dir().join(format!("vnab-gui-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let utf8 = dir.join("a.txt");
        std::fs::write(&utf8, "x\ny").unwrap();
        let none = EngineSettings::new();
        let c = generic(&Loc::Path(utf8.clone()), &none, &Task::silent()).unwrap();
        assert_eq!(c.edit.map(|e| e.saved), Some(utf8));
        let gbk = dir.join("b.txt");
        std::fs::write(&gbk, encoding_rs::GBK.encode("你好，世界。今天天气很好。").0).unwrap();
        let mut gb = EngineSettings::new();
        gb.insert("read_encoding".into(), toml::Value::String("gbk".into()));
        let c = generic(&Loc::Path(gbk.clone()), &gb, &Task::silent()).unwrap();
        assert!(c.edit.is_none(), "only UTF-8 is saved in place");
        assert!(c.info.ends_with("gbk"), "{}", c.info);
        let out = export_as(&c, &Loc::Path(gbk.clone()), &dir.join("b.export.txt"), ExportTarget::DefaultConverted, &Task::silent()).unwrap();
        assert_eq!(std::fs::read(out.first().unwrap()).unwrap().get(..3), Some(&b"\xEF\xBB\xBF"[..]));
        // 影片：原文件从文件本身读，不是预览里的空字节。
        let movie = dir.join("m.mp4");
        std::fs::write(&movie, b"not really a movie").unwrap();
        let c = generic(&Loc::Path(movie.clone()), &none, &Task::silent()).unwrap();
        let out = export_as(&c, &Loc::Path(movie), &dir.join("copy.mp4"), ExportTarget::Original, &Task::silent()).unwrap();
        assert_eq!(std::fs::read(&out[0]).unwrap(), b"not really a movie");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn animated_gif_decodes_all_frames_and_enriches_inspect() {
        let mut gif_bytes = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut gif_bytes, 2, 2, &[255, 0, 0, 0, 255, 0]).unwrap();
            enc.set_repeat(gif::Repeat::Infinite).unwrap();
            let mut f0 = gif::Frame::from_indexed_pixels(2, 2, vec![0, 0, 0, 0], None);
            f0.delay = 5; // 50 ms（单位 10 ms）
            enc.write_frame(&f0).unwrap();
            let mut f1 = gif::Frame::from_indexed_pixels(2, 2, vec![1, 1, 1, 1], None);
            f1.delay = 8; // 80 ms（单位 10 ms）
            enc.write_frame(&f1).unwrap();
        }
        let frames = decode_standard_image("gif", &gif_bytes, "anim.gif").unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].delay_ms, 50);
        assert_eq!(frames[1].delay_ms, 80);
        assert_eq!(&frames[0].pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&frames[1].pixels[0..4], &[0, 255, 0, 255]);

        let mut content = Content {
            key: "anim.gif".into(),
            name: "anim.gif".into(),
            bytes: Arc::new(gif_bytes),
            info: String::new(),
            notes: Vec::new(),
            body: Body::Image(frames),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        enrich_inspect(&mut content);
        let rep = content.inspect.as_deref().unwrap();
        assert!(rep.palette.as_ref().is_some_and(|p| p.len() >= 2));
        assert!(!rep.sections.is_empty());
        assert_eq!(generic_media("bgm.mp3"), Media::Audio);
        assert_eq!(generic_media("voice.opus"), Media::Audio);
        assert_eq!(generic_media("track.flac"), Media::Audio);
    }
}
