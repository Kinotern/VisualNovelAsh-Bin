//! 宿主侧插件加载器：加载引擎插件 DLL 并将其包装为普通 [`Engine`] 实例。

use std::any::Any;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use anyhow::{Context as _, Result, bail, ensure};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::abi::{ABI, Answer, Api, Call, ENTRY, Entry, In, Out, Remote, Reply, To, free, serve};
use super::wire::{AudioOut, Blobs, BodyOut, ContentOut, EngineInfo, Field, FrameOut, ItemOut, LocOut, LocRef, MovieOut, Opened, Sender, SupportTable, method};
use crate::browse::{
    Audio, Body, Content, Edit, EngineLoc, EngineSettings, ExportAction, Frame, ImportAction, Item, LayerSource, Layered, Live2d, Loc, Merged, MovieOpener,
    MovieScore, MovieSource, MovieStream, SettingField, Tool,
};
use crate::engine::{Engine, Facet, Gallery, GalleryExport, GalleryInfo, Game, MenuEntry, Support};
use crate::log::{Cat, Line, Record};
use crate::pe::PeImage;
use crate::port::PortOptions;
use crate::task::{ItemError, Task};

/// 已成功加载的插件记录。
pub struct Plugin {
    pub path: PathBuf,
    pub version: String,
    pub engine: &'static dyn Engine,
}

/// 加载失败的插件 DLL 记录。
#[derive(Debug, Clone)]
pub struct Problem {
    pub path: PathBuf,
    pub error: String,
}

static PLUGINS: RwLock<Vec<&'static Plugin>> = RwLock::new(Vec::new());
static PROBLEMS: RwLock<Vec<Problem>> = RwLock::new(Vec::new());
/// 按插件编号索引的远端函数表列表。
static PEERS: RwLock<Vec<Remote>> = RwLock::new(Vec::new());

/// 当前向插件暴露的宿主任务表。
static TASKS: OnceLock<RwLock<HashMap<u64, Task>>> = OnceLock::new();
static NEXT_TASK: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// 当前线程正在供插件识别的可执行文件映像指针。
    static PE: Cell<*const PeImage> = const { Cell::new(std::ptr::null()) };
}

fn tasks() -> &'static RwLock<HashMap<u64, Task>> {
    TASKS.get_or_init(RwLock::default)
}

/// RAII 守卫：在作用域内向插件暴露指定任务编号。
struct Shared(u64);

impl Shared {
    fn new(task: &Task) -> Self {
        let id = NEXT_TASK.fetch_add(1, Ordering::Relaxed);
        tasks().write().unwrap_or_else(PoisonError::into_inner).insert(id, task.clone());
        Self(id)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        tasks().write().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
    }
}

/// 返回所有已加载插件列表。
#[must_use]
pub fn plugins() -> Vec<&'static Plugin> {
    PLUGINS.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// 返回所有加载失败的 DLL 及其原因。
#[must_use]
pub fn problems() -> Vec<Problem> {
    PROBLEMS.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// 返回已加载插件提供的全部引擎。
#[must_use]
pub(crate) fn engines() -> Vec<&'static dyn Engine> {
    plugins().iter().map(|p| p.engine).collect()
}

/// 返回插件目录（宿主可执行文件旁的 `plugin` 目录）。无法获取自身路径时报错
/// （不回退到相对路径，以免误加载游戏目录中的 `plugin`）。
pub fn folder() -> Result<PathBuf> {
    let exe = std::env::current_exe().with_context(|| tr!("找不到程序自身的路径", "cannot locate the running program"))?;
    let dir = exe.parent().with_context(|| trf!("{} 没有上一级目录", "{} has no parent folder", exe.display()))?;
    Ok(dir.join("plugin"))
}

/// 枚举目录下的候选插件 DLL。仅匹配 `vnab_*.dll`，避免误扫游戏目录 `plugin` 下的自带 DLL；
/// 目录不存在视作无插件，目录不可读则报错。
fn candidates(dir: &Path) -> Result<Vec<PathBuf>> {
    let named = |p: &PathBuf| {
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        name.starts_with("vnab_") && name.ends_with(std::env::consts::DLL_SUFFIX) && p.is_file()
    };
    let list = match std::fs::read_dir(dir) {
        Ok(list) => list,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取插件目录 {}", "cannot read the plugin folder {}", dir.display()))),
    };
    let mut out = Vec::new();
    for e in list {
        let p = e.with_context(|| trf!("无法读取插件目录 {}", "cannot read the plugin folder {}", dir.display()))?.path();
        if named(&p) {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// 加载 [`folder`] 下的全部插件；应在首次使用引擎前调用一次。
/// 加载失败的 DLL（以及插件目录无法定位或读取的错误）记入 [`problems`]。
pub fn load() {
    match folder().and_then(|dir| candidates(&dir).map(|c| (dir, c))) {
        Ok((_, list)) => load_files(list.into_iter()),
        Err(e) => {
            let path = folder().unwrap_or_default();
            PROBLEMS.write().unwrap_or_else(PoisonError::into_inner).push(Problem { path, error: format!("{e:#}") });
        }
    }
}

// ------------------------------------------------------------ 无错误返回值方法的失败上报

/// 无返回错误通道的插件调用失败时的即时通知回调。
type Teller = Box<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Default)]
struct FailedState {
    pending: Vec<ItemError>,
    told: HashSet<String>,
}

static TELLER: RwLock<Option<Teller>> = RwLock::new(None);
/// 按插件（`Remote::key`）隔离的去重失败记录，待下一次任务合并上报。
static FAILED: OnceLock<Mutex<HashMap<usize, FailedState>>> = OnceLock::new();

fn failed_map() -> &'static Mutex<HashMap<usize, FailedState>> {
    FAILED.get_or_init(Mutex::default)
}

/// 注册无错误返回值的插件方法（列表、文案、菜单、工具等）失败时的展示回调（GUI 控制台或终端；
/// 未设置时写入 stderr）。同类错误去重仅提示一次，并附带到该插件的下一次任务中使其失败。
pub fn on_failure(f: impl Fn(&str, &str) + Send + Sync + 'static) {
    *TELLER.write().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(f));
}

/// 处理无错误返回值方法的失败：即时上报、挂入该插件的下一次任务，并返回默认值。
fn failed<T: Default>(remote: Remote, what: &str, r: Result<T>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => {
            let error = format!("{e:#}");
            let key = format!("{what}\0{error}");
            let mut map = failed_map().lock().unwrap_or_else(PoisonError::into_inner);
            let state = map.entry(remote.key()).or_default();
            if !state.pending.iter().any(|x| x.item == what && x.error == error) {
                state.pending.push(ItemError { item: what.to_owned(), error: error.clone() });
            }
            if state.told.insert(key) {
                drop(map);
                let title = trf!("插件调用失败：{what}", "plugin call failed: {what}");
                match TELLER.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    Some(tell) => tell(&title, &error),
                    None => eprintln!("{title}: {error}"),
                }
            }
            T::default()
        }
    }
}

/// 取出并清空 `remote` 暂存的失败项以并入当前任务。
fn take_failed(remote: Remote) -> Vec<ItemError> {
    let mut map = failed_map().lock().unwrap_or_else(PoisonError::into_inner);
    map.get_mut(&remote.key()).map_or_else(Vec::new, |state| std::mem::take(&mut state.pending))
}

fn load_files(list: impl Iterator<Item = PathBuf>) {
    for path in list {
        if let Err(e) = load_one(&path) {
            PROBLEMS.write().unwrap_or_else(PoisonError::into_inner).push(Problem { path, error: format!("{e:#}") });
        }
    }
}

fn load_one(path: &Path) -> Result<()> {
    // SAFETY: only DLLs named like a plugin beside the executable are loaded; their entry point is checked below.
    let lib = unsafe { libloading::Library::new(path) }.with_context(|| tr!("无法加载该 DLL", "this DLL cannot be loaded"))?;
    // SAFETY: the symbol has the type of `Entry` in every plugin (exported by `register_engine!`).
    let entry: Entry = *unsafe { lib.get::<Entry>(ENTRY) }.with_context(|| tr!("不是 vnab 的插件", "not a vnab plugin"))?;
    // 插件 DLL 保持常驻直至进程结束（其代码与静态引用可能持续被调用）。
    std::mem::forget(lib);
    // SAFETY: the table is static.
    add(unsafe { attach(entry) }?, path)
}

/// 调用插件入口点并绑定函数表。
///
/// # Safety
/// `entry` 必须是合法的插件入口函数指针。
unsafe fn attach(entry: Entry) -> Result<Remote> {
    let mut peers = PEERS.write().unwrap_or_else(PoisonError::into_inner);
    let peer = peers.len() as u64;
    // SAFETY: promised by the caller; our table is static; `Remote::attach` validates non-null and `api.size`.
    let remote = unsafe { Remote::attach(entry(&raw const API, peer)) }?;
    ensure!(
        remote.abi() == ABI,
        "{}",
        trf!(
            "插件接口版本是 {}，这个程序要 {ABI}：请换成配套的版本",
            "plugin interface version {}, this program needs {ABI}: use matching versions",
            remote.abi()
        )
    );
    peers.push(remote);
    Ok(remote)
}

/// 通过入口函数直接构造未注册的环回测试引擎（仅供测试）。
pub(crate) fn loopback(entry: Entry) -> Result<&'static dyn Engine> {
    // SAFETY: the caller passes the entry point `register_engine!` made.
    let remote = unsafe { attach(entry) }?;
    Ok(far(remote, remote.ask(To { method: method::INFO, ..To::default() }, &())?))
}

fn far(remote: Remote, info: EngineInfo) -> &'static FarEngine {
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let subdirs: Vec<&'static str> = info.subdirs.into_iter().map(leak).collect();
    let engine: &'static FarEngine = Box::leak(Box::new(FarEngine {
        remote,
        id: leak(info.id),
        name: leak(info.name),
        subdirs: Box::leak(subdirs.into_boxed_slice()),
        supersedes: info.supersedes.map(leak),
        this: OnceLock::new(),
        support: OnceLock::new(),
        settings_zh: OnceLock::new(),
        settings_en: OnceLock::new(),
    }));
    let _ = engine.this.set(engine);
    engine
}

fn add(remote: Remote, path: &Path) -> Result<()> {
    let info: EngineInfo = remote.ask(To { method: method::INFO, ..To::default() }, &())?;
    let version = info.version.clone();
    let mut list = PLUGINS.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(p) = list.iter().find(|p| p.engine.id() == info.id) {
        bail!("{}", trf!("引擎 {} 已经由 {} 提供", "engine {} is already provided by {}", info.id, p.path.display()));
    }
    let engine = far(remote, info);
    list.push(Box::leak(Box::new(Plugin { path: path.to_path_buf(), version, engine })));
    list.sort_by_key(|p| p.engine.id());
    Ok(())
}

// ------------------------------------------------------------ 插件 → 宿主

fn dispatch(i: &In<'_>, _: &mut Vec<ItemError>) -> Result<Out> {
    let task = || tasks().read().unwrap_or_else(PoisonError::into_inner).get(&i.task).cloned();
    match i.method {
        method::TASK_STAGE => {
            let (title, total): (String, u64) = i.args()?;
            if let Some(t) = task() {
                t.stage(&title, total);
            }
            Out::of(&())
        }
        method::TASK_PROGRESS => {
            let (done, total): (u64, u64) = i.args()?;
            if let Some(t) = task() {
                t.set_progress(done, total);
            }
            Out::of(&())
        }
        method::TASK_DETAIL => {
            let text: String = i.args()?;
            if let Some(t) = task() {
                t.detail(text);
            }
            Out::of(&())
        }
        method::TASK_RECORD => {
            let r: Record = i.args()?;
            if let Some(t) = task() {
                t.put(r);
            }
            Out::of(&())
        }
        method::TASK_END => {
            let line: Option<Line> = i.args()?;
            if let Some(t) = task() {
                match line {
                    Some(l) => t.end(l),
                    None => t.end_quiet(),
                }
            }
            Out::of(&())
        }
        method::TASK_STDOUT => {
            let text: String = i.args()?;
            if let Some(t) = task() {
                t.stdout(text);
            }
            Out::of(&())
        }
        // 任务已结束：仍在为其执行的插件回调应视为已取消并尽快停止。
        method::TASK_CANCELLED => Out::of(&task().is_none_or(|t| t.is_cancelled())),
        method::PE_HAS => {
            let (marker, overlay): (serde_bytes::ByteBuf, bool) = i.args()?;
            let pe = PE.with(Cell::get);
            // SAFETY: set by `pe_evidence` on this thread for as long as the plugin runs.
            let p = unsafe { pe.as_ref() }.context("the executable being identified is not on the thread the plugin called from")?;
            let found = if overlay { p.overlay_has(&marker) } else { p.has(&marker) };
            Out::of(&found)
        }
        method::DECODE_AUDIO => {
            let (audio, format, inspect) = crate::media::decode_audio_inspect(i.blob(0)?)?;
            let mut s = Sender { blobs: Vec::new(), keep: &|_| 0 };
            let a = s.audio(&Arc::new(audio));
            Out::with(&(a, format, inspect), s.blobs)
        }
        method::DECODE_HCA => {
            let (key, subkey): (u64, u16) = i.args()?;
            let (audio, format) = crate::media::decode_hca(i.blob(0)?, key, subkey)?;
            let mut s = Sender { blobs: Vec::new(), keep: &|_| 0 };
            let a = s.audio(&Arc::new(audio));
            Out::with(&(a, format), s.blobs)
        }
        method::PROBE_VIDEO => {
            let remote = PEERS.read().unwrap_or_else(PoisonError::into_inner).get(i.peer as usize).copied().context("unknown plugin")?;
            let movie = movie_in(remote, i.args()?, i)?;
            Out::of(&crate::media::probe_video(&movie)?)
        }
        method::INSPECT_MEDIA => {
            let name: String = i.args()?;
            Out::of(&crate::media::try_inspect_media(&name, i.blob(0)?)?)
        }
        method::VIDEO_FRAME => {
            let (movie, max_px): (MovieOut, u32) = i.args()?;
            let remote = PEERS.read().unwrap_or_else(PoisonError::into_inner).get(i.peer as usize).copied().context("unknown plugin")?;
            let src = movie_in(remote, movie, i)?;
            let frame = crate::media::video_frame(&src, max_px)?;
            let mut s = Sender { blobs: Vec::new(), keep: &|_| 0 };
            let out = s.frame(frame);
            Out::with(&out, s.blobs)
        }
        n => bail!("unknown host method {n}"),
    }
}

unsafe extern "C" fn call(c: *const Call, out: *mut Reply) {
    // SAFETY: plugins call this through `Remote::call`.
    unsafe { serve(c, out, dispatch) };
}

static API: Api = Api { size: size_of::<Api>() as u32, abi: ABI, call, free };

// ------------------------------------------------------------ 宿主 → 插件

/// 常驻后台回收线程：将 `method::RELEASE` FFI 释放调用从 UI / 调用线程卸载。
fn reaper() -> &'static std::sync::mpsc::Sender<(Remote, u64)> {
    static TX: OnceLock<std::sync::mpsc::Sender<(Remote, u64)>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(Remote, u64)>();
        let _ = std::thread::Builder::new().name("vnab-plugin-reaper".into()).spawn(move || {
            while let Ok((remote, id)) = rx.recv() {
                let _ = remote.call(To { method: method::RELEASE, target: id, ..To::default() }, &(), &[]);
            }
        });
        tx
    })
}

/// 插件侧对象的宿主代理句柄；Drop 时异步发送释放消息。
struct Handle {
    remote: Remote,
    id: u64,
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Err(std::sync::mpsc::SendError((remote, id))) = reaper().send((self.remote, self.id)) {
            let _ = remote.call(To { method: method::RELEASE, target: id, ..To::default() }, &(), &[]);
        }
    }
}

impl Handle {
    fn call<A: Serialize>(&self, method: u32, args: &A) -> Result<Answer> {
        self.remote.call(To { method, target: self.id, ..To::default() }, args, &[]).0
    }

    fn ask<A: Serialize, R: DeserializeOwned>(&self, method: u32, args: &A) -> Result<R> {
        self.call(method, args)?.get()
    }

    /// 携带任务上下文发起调用：透传输出、进度与取消，并在返回后合并单项失败。
    fn with<A: Serialize>(&self, method: u32, args: &A, blobs: &[&[u8]], task: &Task) -> Result<Answer> {
        with_task(self.remote, method, self.id, args, blobs, task)
    }
}

fn with_task<A: Serialize>(remote: Remote, method: u32, target: u64, args: &A, blobs: &[&[u8]], task: &Task) -> Result<Answer> {
    let shared = Shared::new(task);
    let (answer, failed) = remote.call(To { method, target, task: shared.0, peer: 0 }, args, blobs);
    task.add_errors(failed);
    task.add_errors(take_failed(remote));
    answer
}

fn loc_ref(remote: Remote, l: &Loc) -> Result<LocRef> {
    Ok(match l {
        Loc::Path(p) => LocRef::Path(p.clone()),
        Loc::Engine(e) => {
            let far = e.as_any().downcast_ref::<FarLoc>().filter(|f| f.handle.remote.same(remote));
            LocRef::Handle(far.with_context(|| tr!("这个位置不属于这个引擎", "this location belongs to another engine"))?.handle.id)
        }
    })
}

fn loc_in(remote: Remote, l: LocOut) -> Loc {
    match l {
        LocOut::Path(p) => Loc::Path(p),
        LocOut::Engine { handle, key, name, file_name, raw_name, container, root } => {
            Loc::Engine(Arc::new(FarLoc { handle: Handle { remote, id: handle }, key, name, file_name, raw_name, container, root }))
        }
    }
}

fn frames_in(list: Vec<FrameOut>, b: &dyn Blobs) -> Result<Vec<Frame>> {
    list.into_iter().map(|f| f.get(b)).collect()
}

fn movie_in(remote: Remote, m: MovieOut, b: &dyn Blobs) -> Result<MovieSource> {
    Ok(match m {
        MovieOut::File(p) => MovieSource::File(p),
        MovieOut::Range { path, offset, len } => MovieSource::Range { path, offset, len },
        MovieOut::Bytes(i) => MovieSource::Bytes(Arc::new(b.blob(i)?.to_vec())),
        MovieOut::Open(id) => {
            let opener = Handle { remote, id };
            let open: MovieOpener = Arc::new(move || {
                let id = opener.ask(method::STREAM_OPEN, &())?;
                Ok(Box::new(FarStream(Handle { remote, id })) as Box<dyn MovieStream>)
            });
            MovieSource::Open(open)
        }
        MovieOut::WithAudio { video, audio, looping } => {
            MovieSource::WithAudio { video: Box::new(movie_in(remote, *video, b)?), audio: Arc::new(audio.get(b)?), looping }
        }
        MovieOut::Scored { video, scores } => {
            // 先托管所有音频加载器句柄，再解析 `video`，防止 `video` 失败导致句柄泄漏。
            let scores: Vec<MovieScore> = scores
                .into_iter()
                .map(|s| {
                    let loader = Handle { remote, id: s.loader };
                    let audio = Arc::new(move || -> Result<Arc<Audio>> {
                        let a = loader.call(method::AUDIO_LOAD, &())?;
                        Ok(Arc::new(a.get::<AudioOut>()?.get(&a)?))
                    });
                    MovieScore { label: s.label, places: s.places, looping: s.looping, audio }
                })
                .collect();
            MovieSource::Scored { video: Box::new(movie_in(remote, *video, b)?), scores }
        }
    })
}

fn content_in(remote: Remote, c: ContentOut, b: &dyn Blobs) -> Result<Content> {
    // 同步托管 `body` 与 `merged` 的全部句柄再传播错误，避免一方出错时另一方的插件句柄泄漏。
    let body = body_in(remote, c.body, b);
    let merged = c
        .merged
        .map(|m| {
            let super::wire::MergedOut { info, notes, body } = *m;
            body_in(remote, body, b).map(|body| Box::new(Merged { info, notes, body }))
        })
        .transpose();
    let body = body?;
    let merged = merged?;
    Ok(Content {
        key: c.key,
        name: c.name,
        bytes: Arc::new(b.blob(c.bytes)?.to_vec()),
        info: c.info,
        notes: c.notes,
        body,
        edit: c.edit,
        merged,
        diff: c.diff,
        inspect: c.inspect,
    })
}

fn live2d_in(l: super::wire::Live2dOut, b: &dyn Blobs) -> Result<Live2d> {
    Ok(Live2d {
        bytes: Arc::new(b.blob(l.bytes)?.to_vec()),
        mosaic_tag: l.mosaic_tag,
        mosaic_cell: l.mosaic_cell,
        premultiplied: l.premultiplied,
        export_dir: l.export_dir,
    })
}

fn native_word(row: &[u8], j: usize) -> u32 {
    let i = j * 4;
    u32::from_ne_bytes([row[i], row[i + 1], row[i + 2], row[i + 3]])
}

fn body_in(remote: Remote, body: BodyOut, b: &dyn Blobs) -> Result<Body> {
    Ok(match body {
        BodyOut::Mesh(m) => {
            use crate::browse::mesh::{Albedo, Mesh};
            let (vertices, extra) = b.blob(m.vertices)?.as_chunks::<20>();
            let (faces, extra_faces) = b.blob(m.faces)?.as_chunks::<12>();
            let factor = if m.scene { 3 } else { 1 };
            ensure!(
                extra.is_empty()
                    && extra_faces.is_empty()
                    && vertices.len() <= Mesh::MAX_VERTICES * factor
                    && faces.len() <= Mesh::MAX_FACES * factor
                    && m.textures.len() <= 256
            );
            let mut budget = Mesh::MAX_TEX_BYTES;
            let textures = m
                .textures
                .into_iter()
                .map(|(name, f)| {
                    let size = b.blob(f.pixels)?.len();
                    ensure!(size <= budget && f.channels == 4);
                    budget -= size;
                    let frame = f.get(b)?;
                    Ok(Albedo { name, width: frame.width, height: frame.height, rgba: frame.pixels })
                })
                .collect::<Result<_>>()?;
            let mesh = Mesh {
                vertices: vertices.iter().map(|row| std::array::from_fn(|j| f32::from_bits(native_word(row, j)))).collect(),
                faces: faces.iter().map(|row| std::array::from_fn(|j| native_word(row, j))).collect(),
                textures,
                sections: m.sections,
                scene: m.scene,
                environment: m.environment,
                viewpoints: m.viewpoints,
                layout: m.layout,
            };
            mesh.check()?;
            Body::Mesh(Arc::new(mesh))
        }
        BodyOut::Image(f) => Body::Image(frames_in(f, b)?),
        BodyOut::Layered(l) => Body::Layered(layered_in(remote, l, b)?),
        BodyOut::Live2d(l) => Body::Live2d(live2d_in(l, b)?),
        BodyOut::Animation { frames, mut anim, audio } => {
            anim.audio = audio.map(|a| a.get(b).map(Arc::new)).transpose()?;
            Body::Animation { frames: frames_in(frames, b)?, anim }
        }
        BodyOut::Audio(a) => Body::Audio(Arc::new(a.get(b)?)),
        BodyOut::Text { lines, table, tree, syntax } => Body::Text { lines, table, tree: tree.map(Arc::new), syntax },
        BodyOut::Video(m) => Body::Video(movie_in(remote, m, b)?),
        BodyOut::Info(l) => Body::Info(l),
    })
}

fn gallery_media_in(remote: Remote, m: super::wire::GalleryMediaOut, b: &dyn Blobs) -> Result<crate::engine::GalleryMedia> {
    Ok(match m {
        super::wire::GalleryMediaOut::Scene { size, fps, source } => {
            let source = Arc::new(FarScene(Handle { remote, id: source }));
            ensure!(size.iter().all(|&n| (1..=8192).contains(&n)) && (1..=120).contains(&fps), "invalid procedural scene metadata");
            crate::engine::GalleryMedia::Scene(crate::scene::Scene { size, fps, source })
        }
        super::wire::GalleryMediaOut::Layered(l) => crate::engine::GalleryMedia::Layered(layered_in(remote, l, b)?),
        super::wire::GalleryMediaOut::Live2d { live2d, motion } => crate::engine::GalleryMedia::Live2d { live2d: live2d_in(live2d, b)?, motion },
        super::wire::GalleryMediaOut::Animation { frames, mut anim, audio } => {
            anim.audio = audio.map(|a| a.get(b).map(Arc::new)).transpose()?;
            crate::engine::GalleryMedia::Animation { frames: frames_in(frames, b)?, anim }
        }
        super::wire::GalleryMediaOut::Video(v) => crate::engine::GalleryMedia::Video(movie_in(remote, v, b)?),
    })
}

struct FarScene(Handle);
impl crate::scene::Source for FarScene {
    fn sample(&self, request: crate::scene::Request, task: &Task) -> Result<crate::scene::Sample> {
        request.check()?;
        let sample: crate::scene::Sample = self.0.with(method::SCENE_SAMPLE, &request, &[], task)?.get()?;
        sample.check()?;
        Ok(sample)
    }
    fn texture(&self, key: &str, task: &Task) -> Result<crate::scene::Texture> {
        let a = self.0.with(method::SCENE_TEXTURE, &key, &[], task)?;
        let (frame, sampling): (FrameOut, crate::scene::Sampling) = a.get()?;
        Ok(crate::scene::Texture { frame: frame.get(&a)?, sampling })
    }
}

fn layered_in(remote: Remote, l: super::wire::LayeredOut, b: &dyn Blobs) -> Result<Layered> {
    // 在任何 `?` 之前先将 `l.source` 托管到 `Handle`，出错时自动 Drop 释放插件侧对象。
    let source = Arc::new(FarLayers(Handle { remote, id: l.source }));
    let layered = Layered { width: l.width, height: l.height, layers: l.layers, composite: l.composite.get(b)?, source, export_dir: l.export_dir };
    layered.check()?;
    Ok(layered)
}

/// 插件里的分层图：合成、取单层都回到插件做。
struct FarLayers(Handle);

impl FarLayers {
    fn frame(&self, method: u32, args: &impl Serialize) -> Result<Frame> {
        let a = self.0.call(method, args)?;
        let f: Option<FrameOut> = a.get()?;
        f.context(tr!("插件没有给出图", "the plugin gave no picture"))?.get(&a)
    }
}

impl LayerSource for FarLayers {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        self.frame(method::LAYERS_COMPOSE, &own)
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        self.frame(method::LAYERS_LAYER, &index)
    }
}

/// 插件侧位置的宿主代理。
struct FarLoc {
    handle: Handle,
    key: String,
    name: String,
    file_name: String,
    raw_name: String,
    container: bool,
    root: Option<PathBuf>,
}

impl EngineLoc for FarLoc {
    fn key(&self) -> String {
        self.key.clone()
    }

    fn cache_key(&self) -> String {
        match self.handle.ask(method::LOC_CACHE_KEY, &()) {
            Ok(k) => k,
            // 上报错误并返回一个不会命中任何缓存的键，防止展示陈旧数据。
            Err(e) => {
                failed::<()>(self.handle.remote, &self.name, Err(e));
                static N: AtomicU64 = AtomicU64::new(0);
                format!("{}\0failed {}", self.key, N.fetch_add(1, Ordering::Relaxed))
            }
        }
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn file_name(&self) -> String {
        self.file_name.clone()
    }

    fn raw_name(&self) -> String {
        self.raw_name.clone()
    }

    fn is_container(&self) -> bool {
        self.container
    }

    fn game_root(&self) -> Option<PathBuf> {
        self.root.clone()
    }

    fn read(&self) -> Result<Vec<u8>> {
        Ok(self.handle.call(method::LOC_READ, &())?.blob(0)?.to_vec())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 插件侧视频流的宿主代理。
struct FarStream(Handle);

impl Read for FarStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let a = self.0.call(method::STREAM_READ, &buf.len()).map_err(std::io::Error::other)?;
        let b = a.blob(0).map_err(std::io::Error::other)?;
        let n = b.len().min(buf.len());
        if let (Some(to), Some(from)) = (buf.get_mut(..n), b.get(..n)) {
            to.copy_from_slice(from);
        }
        Ok(n)
    }
}

impl Seek for FarStream {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let args: (u8, i64) = match pos {
            SeekFrom::Start(n) => (0, i64::try_from(n).map_err(std::io::Error::other)?),
            SeekFrom::Current(n) => (1, n),
            SeekFrom::End(n) => (2, n),
        };
        self.0.ask(method::STREAM_SEEK, &args).map_err(std::io::Error::other)
    }
}

/// RAII 守卫：确保即使发生 unwind 也恢复线程局部 [`PE`] 指针。
struct PeGuard(*const PeImage);

impl PeGuard {
    fn enter(pe: &PeImage) -> Self {
        Self(PE.with(|c| c.replace(std::ptr::from_ref(pe))))
    }
}

impl Drop for PeGuard {
    fn drop(&mut self) {
        PE.with(|c| c.set(self.0));
    }
}

/// 宿主侧对插件引擎的代理包装。
struct FarEngine {
    remote: Remote,
    id: &'static str,
    name: &'static str,
    subdirs: &'static [&'static str],
    supersedes: Option<&'static str>,
    /// 指向自身的 `'static` 引用（随进程常驻）。
    this: OnceLock<&'static FarEngine>,
    /// 缓存的格式支持表（按进程常驻一次，不重复跨边界查询）。
    support: OnceLock<Support>,
    /// 按界面语言缓存的设置项定义（键与类型与语言无关）。
    settings_zh: OnceLock<Vec<SettingField>>,
    settings_en: OnceLock<Vec<SettingField>>,
}

impl FarEngine {
    fn ask<A: Serialize, R: DeserializeOwned>(&self, method: u32, args: &A) -> Result<R> {
        self.remote.ask(To { method, ..To::default() }, args)
    }

    /// 将插件返回的 `Opened` 包装为 `FarGame` 实例。
    fn game(&self, o: Opened) -> Result<Arc<dyn Game>> {
        // 插件侧已保护自身写入；此处同步保护宿主侧对游戏目录的写入。
        crate::fsx::protect(&o.root);
        let engine = *self.this.get().context("engine not registered")?;
        Ok(Arc::new(FarGame { handle: Handle { remote: self.remote, id: o.handle }, engine, root: o.root, work: o.work }))
    }
}

impl Engine for FarEngine {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn description(&self) -> String {
        failed(self.remote, self.id, self.ask(method::DESCRIPTION, &()))
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        let _guard = PeGuard::enter(pe);
        let found = self.ask(method::PE_EVIDENCE, &());
        drop(_guard);
        // 跨边界调用失败应记录至 `PeImage::fault` 导致识别失败，而非误判为“无证据”。
        found.unwrap_or_else(|e| {
            pe.fail(&e.context(trf!("插件 {} 无法检测此程序", "plugin {} cannot search this executable", self.id)));
            false
        })
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        self.ask(method::LAYOUT, &dir)
    }

    fn local_layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        self.ask(method::LOCAL_LAYOUT, &dir)
    }

    fn subdirs(&self) -> &'static [&'static str] {
        self.subdirs
    }

    fn supersedes(&self) -> Option<&'static str> {
        self.supersedes
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        self.open_task(root, &Task::silent())
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        self.game(with_task(self.remote, method::OPEN, 0, &root, &[], task)?.get()?)
    }

    fn support(&self) -> Support {
        if let Some(s) = self.support.get() {
            return s.clone();
        }
        let leak = |v: Vec<String>| -> Vec<&'static str> { v.into_iter().map(|s| &*Box::leak(s.into_boxed_str())).collect() };
        match self.ask::<_, SupportTable>(method::SUPPORT, &()) {
            Ok(s) => {
                let built = Support { archive: leak(s.archive), audio: leak(s.audio), image: leak(s.image), script: leak(s.script), video: leak(s.video) };
                self.support.get_or_init(|| built).clone()
            }
            Err(e) => failed(self.remote, self.id, Err(e)),
        }
    }

    fn settings(&self) -> Vec<SettingField> {
        failed(self.remote, self.id, self.fields().map(<[SettingField]>::to_vec))
    }

    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        with_task(self.remote, method::RUN, 0, &args, &[], task)?;
        // 即使引擎未显式报错，只要存在单项失败也应令命令失败。
        task.summary()
    }

    fn help(&self) -> String {
        failed(self.remote, self.id, self.ask(method::HELP, &()))
    }

    fn menu(&self) -> Vec<MenuEntry> {
        failed(self.remote, self.id, self.ask(method::MENU, &()))
    }
}

impl FarEngine {
    fn fetch_fields(&self) -> Result<Vec<SettingField>> {
        // 字段键名固定不变：按字符串去重常驻一次。
        static KEYS: RwLock<Vec<&'static str>> = RwLock::new(Vec::new());
        let key = |k: String| -> &'static str {
            let mut keys = KEYS.write().unwrap_or_else(PoisonError::into_inner);
            if let Some(x) = keys.iter().find(|x| **x == k) {
                return x;
            }
            let s: &'static str = Box::leak(k.into_boxed_str());
            keys.push(s);
            s
        };
        let list: Vec<Field> = self.ask(method::SETTINGS, &())?;
        Ok(list.into_iter().map(|f| SettingField { key: key(f.key), title: f.title, note: f.note, kind: f.kind }).collect())
    }

    /// 按当前界面语言获取设置项列表（按语言缓存）。
    fn fields(&self) -> Result<&[SettingField]> {
        let slot = if crate::i18n::zh() { &self.settings_zh } else { &self.settings_en };
        if let Some(cached) = slot.get() {
            return Ok(cached);
        }
        let fetched = self.fetch_fields()?;
        Ok(slot.get_or_init(|| fetched))
    }

    /// 获取用于校验与键过滤的设置定义（与语言无关，最多拉取一次）。
    fn schema(&self) -> Result<&[SettingField]> {
        if let Some(cached) = self.settings_zh.get().or_else(|| self.settings_en.get()) {
            return Ok(cached);
        }
        self.fields()
    }
}

/// 插件侧游戏实例的宿主代理。
struct FarGame {
    handle: Handle,
    engine: &'static FarEngine,
    root: PathBuf,
    work: PathBuf,
}

fn item_out(i: &Item, loc: LocRef) -> ItemOut<LocRef> {
    ItemOut { name: i.name.clone(), kind: i.kind, size: i.size, count: i.count, time: i.time, loc, tag: i.tag.clone() }
}

impl FarGame {
    fn loc(&self, l: &Loc) -> Result<LocRef> {
        loc_ref(self.handle.remote, l)
    }

    fn settings_and_item(&self, i: &Item, settings: &EngineSettings) -> Option<(EngineSettings, ItemOut<LocRef>)> {
        failed(self.handle.remote, &i.name, self.filter(settings).and_then(|s| Ok((s, item_out(i, self.loc(&i.loc)?)))).map(Some))
    }

    /// 对照引擎设置定义校验设置值，仅保留已声明的引擎键与宿主全局键。
    fn filter(&self, settings: &EngineSettings) -> Result<EngineSettings> {
        let fields = self.engine.schema()?;
        crate::browse::check_settings(fields, settings)?;
        let mut out = EngineSettings::new();
        for (k, v) in settings {
            let keep = crate::browse::ENCODING_KEYS.contains(&k.as_str())
                || k == crate::browse::VIRTUAL_PATHS
                || k == crate::browse::FILL_DIFF
                || fields.iter().any(|f| f.key == k);
            if keep {
                out.insert(k.clone(), v.clone());
            }
        }
        Ok(out)
    }
}

impl Game for FarGame {
    fn engine(&self) -> &'static dyn Engine {
        self.engine
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn work(&self) -> PathBuf {
        self.work.clone()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }

    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        let settings = self.filter(settings)?;
        let a = self.handle.with(method::CHILDREN, &(self.loc(loc)?, &settings), &[], task)?;
        let list: Vec<ItemOut<LocOut>> = a.get()?;
        let remote = self.handle.remote;
        let one = |i: ItemOut<LocOut>| Item { name: i.name, kind: i.kind, size: i.size, count: i.count, time: i.time, loc: loc_in(remote, i.loc), tag: i.tag };
        Ok(list.into_iter().map(one).collect())
    }

    fn is_archive(&self, path: &Path) -> bool {
        failed(self.handle.remote, &path.display().to_string(), self.handle.ask(method::IS_ARCHIVE, &path))
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        let settings = self.filter(settings)?;
        let a = self.handle.with(method::LOAD, &(self.loc(loc)?, &settings), &[], task)?;
        content_in(self.handle.remote, a.get()?, &a)
    }

    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        failed(self.handle.remote, self.engine.id, self.filter(settings).and_then(|s| self.handle.ask(method::TOOLS, &s)))
    }

    fn item_tools(&self, i: &Item, settings: &EngineSettings) -> Vec<Tool> {
        let Some((s, item)) = self.settings_and_item(i, settings) else { return Vec::new() };
        failed(self.handle.remote, &i.name, self.handle.ask(method::ITEM_TOOLS, &(item, &s)))
    }

    fn search_text(&self, i: &Item, settings: &EngineSettings, task: &Task) -> Result<Option<Vec<String>>> {
        let settings = self.filter(settings)?;
        let item = item_out(i, self.loc(&i.loc)?);
        self.handle.with(method::SEARCH_TEXT, &(item, &settings), &[], task)?.get()
    }

    fn analyze(&self) -> Vec<(String, String)> {
        failed(self.handle.remote, self.engine.id, self.handle.ask(method::ANALYZE, &()))
    }

    fn background_title(&self) -> Option<String> {
        failed(self.handle.remote, self.engine.id, self.handle.ask(method::LATER_TITLE, &()))
    }

    fn background(&self, task: &Task) -> Result<()> {
        self.handle.with(method::LATER, &(), &[], task)?.get::<()>()?;
        task.summary()
    }

    fn revision(&self) -> u64 {
        failed(self.handle.remote, self.engine.id, self.handle.ask(method::REVISION, &()))
    }

    fn menu_choices(&self, source: &str, work: &Path) -> Result<Vec<(String, String)>> {
        self.handle.ask(method::MENU_CHOICES, &(source, work))
    }

    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        let settings = self.filter(settings)?;
        let done: String = self.handle.with(method::REBUILD, &(edit, text, &settings), &[], task)?.get()?;
        // 即使引擎未显式报错，只要存在单项失败也应令回编失败。
        task.summary()?;
        Ok(done)
    }

    fn gallery(&self, settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        let settings = self.filter(settings)?;
        let found: Option<u64> = self.handle.with(method::GALLERY, &settings, &[], task)?.get()?;
        let remote = self.handle.remote;
        Ok(found.map(|id| Arc::new(FarGallery { handle: Handle { remote, id } }) as Arc<dyn Gallery>))
    }

    fn export_port(&self, out: &Path, options: &PortOptions, settings: &EngineSettings, task: &Task) -> Result<String> {
        let settings = self.filter(settings)?;
        let summary: String = self.handle.with(method::EXPORT_PORT, &(out, options, &settings), &[], task)?.get()?;
        // 资源、场景或悬空引用等单项失败同样令导出失败，即使引擎未显式返回错误。
        if !task.errors().is_empty() {
            task.info(Cat::Port, summary.clone());
        }
        task.summary()?;
        Ok(summary)
    }

    fn export_actions(&self, i: &Item, settings: &EngineSettings) -> Vec<ExportAction> {
        let Some((s, item)) = self.settings_and_item(i, settings) else { return Vec::new() };
        failed(self.handle.remote, &i.name, self.handle.ask(method::EXPORT_ACTIONS, &(item, &s)))
    }

    fn export_item(&self, loc: &Loc, action_id: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        let settings = self.filter(settings)?;
        let summary: String = self.handle.with(method::EXPORT_ITEM, &(self.loc(loc)?, action_id, dest, &settings), &[], task)?.get()?;
        task.summary()?;
        Ok(summary)
    }

    fn import_actions(&self, i: &Item, settings: &EngineSettings) -> Vec<ImportAction> {
        let Some((s, item)) = self.settings_and_item(i, settings) else { return Vec::new() };
        failed(self.handle.remote, &i.name, self.handle.ask(method::IMPORT_ACTIONS, &(item, &s)))
    }

    fn import_item(&self, loc: &Loc, action_id: &str, source: Option<&Path>, settings: &EngineSettings, task: &Task) -> Result<String> {
        let settings = self.filter(settings)?;
        let summary: String = self.handle.with(method::IMPORT_ITEM, &(self.loc(loc)?, action_id, source, &settings), &[], task)?.get()?;
        task.summary()?;
        Ok(summary)
    }

    fn write_item(&self, loc: &Loc, action_id: &str, payload: &[u8], settings: &EngineSettings, task: &Task) -> Result<String> {
        let settings = self.filter(settings)?;
        let summary: String = self.handle.with(method::WRITE_ITEM, &(self.loc(loc)?, action_id, &settings), &[payload], task)?.get()?;
        task.summary()?;
        Ok(summary)
    }
}

/// 插件侧立绘 / CG 图库的宿主代理。
struct FarGallery {
    handle: Handle,
}

impl Gallery for FarGallery {
    fn index(&self) -> Vec<crate::engine::GalleryGroup> {
        failed(self.handle.remote, tr!("图库", "gallery"), self.handle.ask(method::INDEX, &()))
    }

    fn stamp(&self) -> Option<String> {
        failed(self.handle.remote, tr!("图库", "gallery"), self.handle.ask(method::GALLERY_STAMP, &()))
    }

    fn layered(&self, item: &str, variant: &str) -> Result<Option<Layered>> {
        let a = self.handle.call(method::GALLERY_LAYERED, &(item, variant))?;
        a.get::<Option<super::wire::LayeredOut>>()?.map(|l| layered_in(self.handle.remote, l, &a)).transpose()
    }

    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<crate::engine::GalleryMedia>> {
        let a = self.handle.with(method::GALLERY_MEDIA, &(item, variant), &[], task)?;
        a.get::<Option<super::wire::GalleryMediaOut>>()?.map(|m| gallery_media_in(self.handle.remote, m, &a)).transpose()
    }

    fn thumb(&self, item: &str, variant: &str, max_px: u32) -> Result<Option<Frame>> {
        let a = self.handle.call(method::GALLERY_THUMB, &(item, variant, max_px))?;
        a.get::<Option<FrameOut>>()?.map(|f| f.get(&a)).transpose()
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        failed(self.handle.remote, item, self.handle.ask(method::VARIANTS, &item))
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        let a = self.handle.with(method::RENDER, &(item, variant), &[], task)?;
        frames_in(a.get()?, &a)
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        failed(self.handle.remote, tr!("图库", "gallery"), self.handle.ask(method::BACKGROUNDS, &()))
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        let a = self.handle.call(method::BACKGROUND, &key)?;
        a.get::<Option<FrameOut>>()?.map(|f| f.get(&a)).transpose()
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        let bg = options.background.as_ref();
        let frame = bg.map(|f| FrameOut { width: f.width, height: f.height, channels: f.channels, delay_ms: f.delay_ms, pixels: 0 });
        let blobs: Vec<&[u8]> = bg.map(|f| f.pixels.as_slice()).into_iter().collect();
        let n: usize = self.handle.with(method::EXPORT, &(items, out, options.trim, frame), &blobs, task)?.get()?;
        task.summary()?;
        Ok(n)
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        failed(self.handle.remote, item, self.handle.ask(method::GALLERY_INFO, &(item, variant)))
    }

    fn facets(&self, item: &str) -> Vec<Facet> {
        failed(self.handle.remote, item, self.handle.ask(method::FACETS, &item))
    }

    fn facets_with(&self, item: &str, selected: &BTreeMap<String, String>) -> Vec<Facet> {
        failed(self.handle.remote, item, self.handle.ask(method::FACETS_WITH, &(item, selected)))
    }

    fn variants_with(&self, item: &str, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
        failed(self.handle.remote, item, self.handle.ask(method::VARIANTS_WITH, &(item, facets)))
    }

    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        let a = self.handle.call(method::LAYER_IMAGE, &(item, variant, layer))?;
        a.get::<Option<FrameOut>>()?.map(|f| f.get(&a)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plugin_names_are_candidates() {
        let d = std::env::temp_dir().join(format!("vnab-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for f in ["vnab_a.dll", "VNAB_B.dll", "game.dll", "vnab_b.txt", "vnab_c.dll.1.old"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        assert_eq!(candidates(&d).unwrap(), [d.join("VNAB_B.dll"), d.join("vnab_a.dll")]);
        // 非法 DLL 仅记录为问题，不致整个加载流程崩溃。
        load_files(candidates(&d).unwrap().into_iter());
        assert!(problems().iter().any(|p| p.path.ends_with("VNAB_B.dll")));
        // 目录不存在返回空列表；目标路径为普通文件时报错。
        assert!(candidates(&d.join("none")).unwrap().is_empty());
        assert!(candidates(&d.join("vnab_a.dll")).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn failed_calls_are_told_and_fail_the_next_task() {
        unsafe extern "C" fn dummy(_: *const Call, _: *mut Reply) {}
        static API_A: Api = Api { size: size_of::<Api>() as u32, abi: ABI, call: dummy, free };
        static API_B: Api = Api { size: size_of::<Api>() as u32, abi: ABI, call: dummy, free };
        // SAFETY: static tables.
        let ra = unsafe { Remote::attach(&raw const API_A) }.unwrap();
        let rb = unsafe { Remote::attach(&raw const API_B) }.unwrap();
        let v: Vec<u8> = failed(ra, "demo", Err(anyhow::anyhow!("broken")));
        assert!(v.is_empty());
        let _: Vec<u8> = failed(ra, "demo", Err(anyhow::anyhow!("broken")));
        // 失败记录按插件隔离：插件 B 不受插件 A 失败状态影响。
        assert!(take_failed(rb).is_empty());
        let task = Task::silent();
        task.add_errors(take_failed(ra));
        assert_eq!(task.errors().iter().filter(|e| e.item == "demo").count(), 1);
        assert!(task.summary().is_err());
    }

    /// 验证插件发送的任务记录与阶段结束信息能完整送达宿主。
    #[test]
    fn task_messages() {
        use crate::log::{Group, Table};
        use crate::task::Sink;
        use std::sync::Mutex;

        #[derive(Clone, Default)]
        struct Keep(Arc<Mutex<Vec<Record>>>);
        impl Sink for Keep {
            fn record(&self, r: &Record) {
                self.0.lock().unwrap().push(r.clone());
            }
        }
        let keep = Keep::default();
        let task = Task::new(keep.clone());
        let shared = Shared::new(&task);
        let send = |method: u32, data: Vec<u8>| {
            dispatch(&In::arrived(method, shared.0, &data), &mut Vec::new()).unwrap();
        };
        let pack = |v: &dyn erased::Ser| v.bytes();
        send(method::TASK_STAGE, pack(&("data.xp3", 3u64)));
        let mut t = Table::new(&["封包", "成员>"]);
        t.row(["data.xp3", "12"]);
        let group: Record = Group::new(Line::info(Cat::Read, "读取 1 个封包")).with(t).into();
        send(method::TASK_RECORD, pack(&group));
        send(method::TASK_END, pack(&Some(Line::ok(Cat::Unpack, "完成").value("1.0 s"))));
        send(method::TASK_END, pack(&None::<Line>));
        let got = keep.0.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "{got:#?}");
        assert_eq!(got[0], group);
        let Record::Line(end) = &got[1] else { panic!() };
        assert_eq!(end.value, "1.0 s");
        // 宿主未知的方法编号应返回错误。
        assert!(dispatch(&In::arrived(999, shared.0, &pack(&())), &mut Vec::new()).is_err());
    }

    /// 单步进度快照 `(阶段, 细节, 已完成, 总量)`。
    type Step = (String, String, u64, u64);

    /// 测试用进度序列，记录每次变化后的任务状态。
    #[derive(Clone, Default)]
    struct Steps(Arc<std::sync::Mutex<Vec<Step>>>);

    impl Steps {
        fn list(&self) -> Vec<Step> {
            self.0.lock().unwrap().clone()
        }
    }

    /// 记录送达宿主任务的有序事件流（任务本身保留最新值，此处保留时间序）。
    struct StepSink(Steps, std::sync::Mutex<Step>);

    impl crate::task::Sink for StepSink {
        fn stage(&self, title: &str, total: u64) {
            let mut s = self.1.lock().unwrap();
            *s = (title.to_owned(), String::new(), 0, total);
            self.0.0.lock().unwrap().push(s.clone());
        }
        fn progress(&self, done: u64, total: u64) {
            let mut s = self.1.lock().unwrap();
            (s.2, s.3) = (done, total);
            self.0.0.lock().unwrap().push(s.clone());
        }
        fn detail(&self, text: &str) {
            let mut s = self.1.lock().unwrap();
            s.1 = text.to_owned();
            self.0.0.lock().unwrap().push(s.clone());
        }
    }

    fn step_task() -> (Task, Steps) {
        let steps = Steps::default();
        (Task::new(StepSink(steps.clone(), std::sync::Mutex::default())), steps)
    }

    /// 测试用模拟引擎：打开时分三步上报封包进度与细节；同时覆盖支持表/设置缓存、设置键过滤、
    /// `Body::Live2d` + `merged` 与 `Task::stdout` 等插件边界特性（因 `guest::entry` 按进程绑定单个 `Engine`）。
    struct Demo;

    struct DemoGame(PathBuf);

    static DEMO_SETTINGS_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static DEMO_SUPPORT_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static DEMO_SEEN_KEYS: std::sync::LazyLock<std::sync::Mutex<Vec<String>>> = std::sync::LazyLock::new(Default::default);

    impl Engine for Demo {
        fn id(&self) -> &'static str {
            "demo-progress"
        }
        fn name(&self) -> &'static str {
            "Demo"
        }
        fn description(&self) -> String {
            String::new()
        }
        fn layout_evidence(&self, _: &Path) -> Result<Option<String>> {
            Ok(None)
        }
        fn local_layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
            Ok(Some(format!("local {}", dir.display())))
        }
        fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
            Ok(Arc::new(DemoGame(root.to_path_buf())))
        }
        fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
            task.stage("读封包索引", 3);
            for n in 0..3 {
                task.check()?;
                task.detail(format!("{n}.xp3"));
                task.advance(1);
            }
            task.end_quiet();
            self.open(root)
        }
        fn support(&self) -> Support {
            DEMO_SUPPORT_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Support { archive: vec![".arc"], ..Support::default() }
        }
        fn settings(&self) -> Vec<SettingField> {
            DEMO_SETTINGS_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            vec![SettingField { key: "known_flag", title: "Flag".into(), note: String::new(), kind: crate::browse::SettingKind::Bool { default: false } }]
        }
        fn run(&self, args: &[String], task: &Task) -> Result<()> {
            if args.first().map(String::as_str) == Some("burst") {
                task.stage("burst", 1000);
                for _ in 0..1000 {
                    task.check()?;
                    task.advance(1);
                }
                task.end_quiet();
                return Ok(());
            }
            task.stdout("engine = \"demo-progress\"\n");
            Ok(())
        }
        fn help(&self) -> String {
            String::new()
        }
        fn menu(&self) -> Vec<MenuEntry> {
            Vec::new()
        }
    }

    impl Game for DemoGame {
        fn gallery(&self, _: &EngineSettings, _: &Task) -> Result<Option<Arc<dyn Gallery>>> {
            Ok(Some(Arc::new(DemoSceneGallery)))
        }
        fn engine(&self) -> &'static dyn Engine {
            &Demo
        }
        fn root(&self) -> &Path {
            &self.0
        }
        fn children(&self, _: &Loc, s: &EngineSettings) -> Result<Vec<Item>> {
            *DEMO_SEEN_KEYS.lock().unwrap() = s.keys().cloned().collect();
            Ok(Vec::new())
        }
        fn children_task(&self, loc: &Loc, s: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
            task.stage("分段重组", 0);
            task.detail("认出 2");
            task.check()?;
            self.children(loc, s)
        }
        fn is_archive(&self, _: &Path) -> bool {
            false
        }
        fn load(&self, loc: &Loc, _: &EngineSettings, _: &Task) -> Result<Content> {
            if loc.name() == "animation-with-audio" {
                let mut c = self.load(&Loc::Path("r".into()), &EngineSettings::new(), &Task::silent())?;
                let crate::engine::GalleryMedia::Animation { frames, anim } = demo_sound_anim() else { unreachable!() };
                c.body = Body::Animation { frames, anim };
                return Ok(c);
            }
            if loc.name() == "mesh" {
                let mut model = self.load(&Loc::Path("r".into()), &EngineSettings::new(), &Task::silent())?;
                model.body = Body::Mesh(Arc::new(crate::browse::mesh::Mesh {
                    vertices: vec![[0.; 5], [1., 0., 0., 1., 0.], [0., 0., 1., 0., 1.]],
                    faces: vec![[0, 1, 2]],
                    textures: vec![crate::browse::mesh::Albedo { name: "base".into(), width: 1, height: 1, rgba: vec![23, 42, 68, 255] }],
                    sections: vec![crate::browse::mesh::Section { end: 1, texture: Some(0), surface: crate::browse::mesh::Surface::Masked }],
                    scene: true,
                    environment: crate::browse::mesh::Environment {
                        lights: vec![],
                        fog: Some(crate::browse::mesh::Fog { height: 40., half_height: 35., distance: 800., color: [1.; 3] }),
                    },
                    layout: Some(crate::browse::mesh::LayoutSelect {
                        setting: "layout".into(),
                        selected: "base".into(),
                        options: vec![("base".into(), "Base".into())],
                    }),
                    viewpoints: vec![crate::browse::mesh::Viewpoint {
                        name: "test camera".into(),
                        position: [0.; 3],
                        axes: [[0., 1., 0.], [0., 0., -1.], [1., 0., 0.]],
                        fov: 80.,
                    }],
                }));
                return Ok(model);
            }
            Ok(Content {
                key: "live2d".into(),
                name: "model.moc3".into(),
                info: "Live2D".into(),
                notes: vec![crate::browse::prop("v", "4")],
                body: Body::Live2d(crate::browse::Live2d {
                    bytes: Arc::new(vec![1, 2, 3, 4]),
                    mosaic_tag: Some("m".into()),
                    mosaic_cell: 8.5,
                    premultiplied: true,
                    export_dir: Some(PathBuf::from("model/out")),
                }),
                bytes: Arc::new(vec![1, 2, 3, 4]),
                edit: None,
                merged: Some(Box::new(crate::browse::Merged { info: "merged".into(), notes: vec![], body: Body::Info(vec!["ok".into()]) })),
                diff: Some(Box::new(crate::diff::diff_lines(&["old".into()], &["new".into()], "base.xp3"))),
                inspect: Some(Box::new(crate::inspect::InspectReport {
                    sections: vec![crate::inspect::MetaSection {
                        id: "header".into(),
                        title: "Header".into(),
                        rows: vec![crate::inspect::MetaRow::new("k", "v")],
                    }],
                    ..Default::default()
                })),
            })
        }
        fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
            Vec::new()
        }
        fn rebuild(&self, _: &Edit, _: &str, _: &EngineSettings, _: &Task) -> Result<String> {
            bail!("nothing to rebuild")
        }
        fn export_actions(&self, item: &Item, _: &EngineSettings) -> Vec<ExportAction> {
            vec![
                ExportAction::canonical(crate::browse::action_id::EXPORT_PSD, crate::browse::words::export_psd(), format!("{}.psd", item.name))
                    .note(".psd")
                    .produces(crate::browse::Produces::Png),
            ]
        }
        fn export_item(&self, loc: &Loc, action_id: &str, dest: &Path, _: &EngineSettings, _: &Task) -> Result<String> {
            Ok(format!("export:{action_id}:{}:{}", loc.name(), dest.display()))
        }
        fn import_actions(&self, _: &Item, _: &EngineSettings) -> Vec<ImportAction> {
            vec![
                ImportAction::replace(crate::browse::action_id::IMPORT_PSD, crate::browse::words::import_psd(), crate::browse::words::into_archive_out_dir())
                    .extensions(["psd"]),
            ]
        }
        fn import_item(&self, loc: &Loc, action_id: &str, source: Option<&Path>, _: &EngineSettings, _: &Task) -> Result<String> {
            Ok(format!("import:{action_id}:{}:{}", loc.name(), source.map_or_else(|| "none".into(), |p| p.display().to_string())))
        }
        fn write_item(&self, loc: &Loc, action_id: &str, payload: &[u8], _: &EngineSettings, _: &Task) -> Result<String> {
            Ok(format!("write:{action_id}:{}:{}", loc.name(), payload.len()))
        }
    }

    unsafe extern "C" fn demo_entry(host: *const Api, peer: u64) -> *const Api {
        // SAFETY: passed on.
        unsafe { crate::plugin::guest::entry(&Demo, "0", host, peer) }
    }

    static DEMO_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct DemoSceneGallery;
    struct DemoScene;
    static SCENE_DROPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    impl Drop for DemoScene {
        fn drop(&mut self) {
            SCENE_DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl crate::scene::Source for DemoScene {
        fn sample(&self, r: crate::scene::Request, task: &Task) -> Result<crate::scene::Sample> {
            task.check()?;
            r.check()?;
            ensure!(r.seed != 999, "sample fixture error");
            Ok(crate::scene::Sample {
                opaque: false,
                wait: None,
                draws: vec![crate::scene::Draw {
                    texture: "fixture".into(),
                    matrix: [1., 0., 0., 1., r.time as f32, 0.],
                    color: [1.; 4],
                    mask: None,
                    blend: crate::scene::Blend::Over,
                }],
            })
        }
        fn texture(&self, key: &str, task: &Task) -> Result<crate::scene::Texture> {
            task.check()?;
            ensure!(key == "fixture", "unknown fixture texture");
            Ok(crate::scene::Texture {
                frame: Frame { width: 1, height: 1, channels: 4, delay_ms: 0, pixels: vec![8, 16, 32, 128] },
                sampling: crate::scene::Sampling { linear: false, wrap: [crate::scene::Wrap::Repeat, crate::scene::Wrap::Mirror] },
            })
        }
    }
    fn demo_sound_anim() -> crate::engine::GalleryMedia {
        let frames = vec![Frame { width: 1, height: 1, channels: 4, pixels: vec![1, 2, 3, 255], delay_ms: 0 }];
        let anim = crate::browse::Animation {
            steps: vec![crate::browse::AnimStep { frame: Some(0), ticks: 2 }],
            ticks_per_second: 48000.,
            audio: Some(Arc::new(Audio { rate: 48000, channels: vec![vec![0.25, 0.75], vec![-0.25, -0.75]], loop_range: None })),
            ..Default::default()
        };
        crate::engine::GalleryMedia::Animation { frames, anim }
    }

    impl Gallery for DemoSceneGallery {
        fn index(&self) -> Vec<crate::engine::GalleryGroup> {
            vec![]
        }
        fn variants(&self, _: &str) -> Vec<(String, String)> {
            vec![]
        }
        fn facets_with(&self, _: &str, selected: &BTreeMap<String, String>) -> Vec<Facet> {
            let next = if selected.get("outfit").is_some_and(|v| v == "b") { "face_b" } else { "face_a" };
            vec![
                ("outfit".into(), "Outfit".into(), vec![("a".into(), "A".into()), ("b".into(), "B".into())]),
                (next.into(), "Expression".into(), vec![("0".into(), "Default".into())]),
            ]
        }
        fn render(&self, _: &str, _: &str, _: &Task) -> Result<Vec<Frame>> {
            Ok(vec![])
        }
        fn export(&self, _: &[(String, String)], _: &Path, _: &Task) -> Result<usize> {
            Ok(0)
        }
        fn media(&self, key: &str, _: &str, _: &Task) -> Result<Option<crate::engine::GalleryMedia>> {
            if key == "animation-with-audio" {
                return Ok(Some(demo_sound_anim()));
            }
            Ok(Some(crate::engine::GalleryMedia::Scene(crate::scene::Scene { size: [1280, 720], fps: 60, source: Arc::new(DemoScene) })))
        }
    }
    #[test]
    fn procedural_scene_crosses_plugin_boundary_and_releases_source() -> Result<()> {
        let _guard = DEMO_LOCK.lock().unwrap();
        let engine = loopback(demo_entry)?;
        let task = Task::silent();
        let game = engine.open(Path::new("fixture"))?;
        let gallery = game.gallery(&EngineSettings::new(), &task)?.unwrap();
        assert_eq!(gallery.facets_with("", &BTreeMap::new())[1].0, "face_a");
        assert_eq!(gallery.facets_with("", &BTreeMap::from([("outfit".into(), "b".into())]))[1].0, "face_b");
        let dropped = SCENE_DROPS.load(Ordering::SeqCst);
        let Some(crate::engine::GalleryMedia::Scene(scene)) = gallery.media("", "", &task)? else { panic!("scene missing") };
        assert_eq!(scene.size, [1280, 720]);
        assert_eq!(scene.fps, 60);
        let list = scene.source.sample(crate::scene::Request { inputs: Vec::new(), time: 0.5, seed: 7 }, &task)?;
        assert_eq!(list.draws[0].matrix[4], 0.5);
        let t = scene.source.texture(&list.draws[0].texture, &task)?;
        assert_eq!(t.frame.pixels, vec![8, 16, 32, 128]);
        assert!(!t.sampling.linear);
        assert_eq!(t.sampling.wrap, [crate::scene::Wrap::Repeat, crate::scene::Wrap::Mirror]);
        assert!(
            scene.source.sample(crate::scene::Request { inputs: Vec::new(), time: 0., seed: 999 }, &task).unwrap_err().to_string().contains("fixture error")
        );
        assert!(scene.source.texture("bad", &task).is_err());
        let cancelled = Task::silent();
        cancelled.cancel();
        assert!(scene.source.sample(crate::scene::Request { inputs: Vec::new(), time: 0., seed: 7 }, &cancelled).is_err());
        drop(scene);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while SCENE_DROPS.load(Ordering::SeqCst) == dropped && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5))
        }
        assert_eq!(SCENE_DROPS.load(Ordering::SeqCst), dropped + 1);
        Ok(())
    }

    /// 插件打开游戏时报的阶段、进度、细节隔着接口原样到宿主的任务；宿主取消了，插件在下一个检查点停下。
    #[test]
    fn opening_reports_progress_and_stops_when_cancelled() {
        let _lock = DEMO_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let far = loopback(demo_entry).unwrap();
        let root = std::env::temp_dir().join(format!("vnab-open-task-{}", std::process::id()));
        assert_eq!(far.local_layout_evidence(&root).unwrap(), Some(format!("local {}", root.display())));
        let (task, steps) = step_task();
        let g = far.open_task(&root, &task).unwrap();
        assert_eq!(g.root(), root);
        let got = steps.list();
        assert_eq!(got.first(), Some(&("读封包索引".to_owned(), String::new(), 0, 3)));
        assert_eq!(got.last(), Some(&("读封包索引".to_owned(), "2.xp3".to_owned(), 3, 3)));
        assert!(got.contains(&("读封包索引".to_owned(), "1.xp3".to_owned(), 1, 3)), "{got:?}");
        // 宿主的任务里留着最后的样子（界面轮询它）。
        assert_eq!(task.snapshot().text(), "读封包索引 3 / 3 · 2.xp3");
        // 列出也带任务。
        let (task, _) = step_task();
        assert!(g.children_task(&Loc::Path(root.clone()), &EngineSettings::new(), &task).unwrap().is_empty());
        assert_eq!(task.snapshot().text(), "分段重组 · 认出 2");
        // 取消：插件问宿主，宿主说停，打开失败；宿主按自己的任务认出是取消（错误本身隔着接口只是文字）。
        let (task, steps) = step_task();
        task.cancel();
        assert!(far.open_task(&root, &task).is_err());
        assert!(task.is_cancelled());
        assert_eq!(steps.list().iter().filter(|s| !s.1.is_empty()).count(), 0, "stopped before the first archive");
        let (task, _) = step_task();
        task.cancel();
        assert!(g.children_task(&Loc::Path(root), &EngineSettings::new(), &task).is_err());
    }

    /// 接口版本不符的插件：加载时报错，写明两边的版本（不兼容旧版，没有回退）。
    #[test]
    fn other_abi_is_refused() {
        unsafe extern "C" fn call(_: *const Call, _: *mut Reply) {}
        static OLD: Api = Api { size: size_of::<Api>() as u32, abi: ABI - 1, call, free };
        unsafe extern "C" fn entry(_: *const Api, _: u64) -> *const Api {
            &raw const OLD
        }
        let e = format!("{:#}", loopback(entry).err().unwrap());
        assert!(e.contains(&(ABI - 1).to_string()) && e.contains(&ABI.to_string()), "{e}");
    }

    /// 插件发来的细节到宿主的任务。
    #[test]
    fn detail_messages() {
        let (task, steps) = step_task();
        let shared = Shared::new(&task);
        let data = rmp_serde::to_vec_named(&"evimage.xp3").unwrap();
        dispatch(&In::arrived(method::TASK_DETAIL, shared.0, &data), &mut Vec::new()).unwrap();
        assert_eq!(task.snapshot().detail, "evimage.xp3");
        assert_eq!(steps.list().len(), 1);
    }

    #[test]
    fn bad_api_size_and_guest_size_check() {
        unsafe extern "C" fn call(_: *const Call, _: *mut Reply) {}
        static SMALL: Api = Api { size: 4, abi: ABI, call, free };
        unsafe extern "C" fn bad_entry(_: *const Api, _: u64) -> *const Api {
            &raw const SMALL
        }
        assert!(loopback(bad_entry).is_err());
        // 插件入口同样应拒绝 `size` 与 `Api` 不符的宿主函数表。
        // SAFETY: static `SMALL` pointer.
        let p = unsafe { crate::plugin::guest::entry(&Demo, "0", &raw const SMALL, 1) };
        assert!(p.is_null());
    }

    #[test]
    fn animation_audio_roundtrip() -> Result<()> {
        let _lock = DEMO_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let far = loopback(demo_entry)?;
        let game = far.open(Path::new("r"))?;
        let task = Task::silent();
        let settings = EngineSettings::new();
        let key = "animation-with-audio";
        let c = game.load(&Loc::Path(key.into()), &settings, &task)?;
        let Body::Animation { anim, .. } = c.body else { panic!("missing animation") };
        let lib = game.gallery(&settings, &task)?.context("demo gallery")?;
        let Some(crate::engine::GalleryMedia::Animation { anim: media, .. }) = lib.media(key, key, &task)? else { panic!("missing gallery animation") };
        let a = anim.audio.context("body audio")?;
        let b = media.audio.context("gallery audio")?;
        assert_eq!(a.rate, 48000);
        assert_eq!(a.channels, [vec![0.25, 0.75], vec![-0.25, -0.75]]);
        assert_eq!(a.channels, b.channels);
        Ok(())
    }

    #[test]
    fn abi20_mesh_roundtrip() -> Result<()> {
        let _lock = DEMO_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let far = loopback(demo_entry)?;
        let game = far.open(Path::new("r"))?;
        let preview = game.load(&Loc::Path("mesh".into()), &EngineSettings::new(), &Task::silent())?;
        let Body::Mesh(mesh) = preview.body else { panic!("expected mesh") };
        assert_eq!(mesh.vertices[2], [0., 0., 1., 0., 1.]);
        assert_eq!(mesh.faces, [[0, 1, 2]]);
        assert_eq!(mesh.textures[0].rgba, [23, 42, 68, 255]);
        assert_eq!(mesh.sections[0].texture, Some(0));
        assert!(mesh.scene);
        assert_eq!(mesh.viewpoints[0].fov, 80.);
        assert_eq!(mesh.environment.fog.as_ref().unwrap().height, 40.);
        assert_eq!(mesh.sections[0].surface, crate::browse::mesh::Surface::Masked);
        assert_eq!(mesh.layout.as_ref().map(|v| v.selected.as_str()), Some("base"));
        assert_eq!(*preview.bytes, [1, 2, 3, 4]);
        assert!(preview.merged.is_some());
        Ok(())
    }

    #[test]
    fn abi6_live2d_stdout_settings_filter_and_cache() {
        use std::sync::atomic::Ordering;

        let _lock = DEMO_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let far = loopback(demo_entry).unwrap();
        // `FarEngine` 缓存支持表与设置项（每个实例仅跨边界拉取一次）。
        let sup_before = DEMO_SUPPORT_CALLS.load(Ordering::Relaxed);
        assert_eq!(far.support().archive, [".arc"]);
        assert_eq!(far.support().archive, [".arc"]);
        assert_eq!(DEMO_SUPPORT_CALLS.load(Ordering::Relaxed) - sup_before, 1);

        let g = far.open(Path::new("r")).unwrap();
        let set_before = DEMO_SETTINGS_CALLS.load(Ordering::Relaxed);
        let mut s = EngineSettings::new();
        s.insert("known_flag".into(), true.into());
        s.insert("read_encoding".into(), "gbk".into());
        s.insert(crate::browse::VIRTUAL_PATHS.into(), true.into());
        s.insert("stale_unknown_key".into(), 123.into());
        g.children(&Loc::Path(PathBuf::from("r")), &s).unwrap();
        g.children(&Loc::Path(PathBuf::from("r")), &s).unwrap();
        assert_eq!(DEMO_SETTINGS_CALLS.load(Ordering::Relaxed) - set_before, 1);
        let seen = DEMO_SEEN_KEYS.lock().unwrap().clone();
        assert!(seen.contains(&"known_flag".to_owned()));
        assert!(seen.contains(&"read_encoding".to_owned()));
        assert!(seen.contains(&crate::browse::VIRTUAL_PATHS.to_owned()));
        assert!(!seen.contains(&"stale_unknown_key".to_owned()), "undeclared key leaked across FFI: {seen:?}");

        // 验证 `Body::Live2d` 与 `Content::merged` 跨插件边界完整往返。
        let direct = DemoGame(PathBuf::from("r")).load(&Loc::Path(PathBuf::from("r")), &EngineSettings::new(), &Task::silent()).unwrap();
        let via_ffi = g.load(&Loc::Path(PathBuf::from("r")), &EngineSettings::new(), &Task::silent()).unwrap();
        let Body::Live2d(ref l) = via_ffi.body else { panic!("expected Live2d") };
        assert_eq!((l.bytes.as_slice(), l.mosaic_tag.as_deref(), l.mosaic_cell, l.premultiplied), (&[1, 2, 3, 4][..], Some("m"), 8.5, true));
        assert_eq!(l.export_dir.as_deref(), Some(Path::new("model/out")));
        assert!(via_ffi.merged.is_some());
        crate::plugin::verify::same_content(&direct, &via_ffi).unwrap();

        // 验证 `Task::stdout` 跨插件边界无损直出。
        #[derive(Clone, Default)]
        struct OutSink(Arc<std::sync::Mutex<String>>);
        impl crate::task::Sink for OutSink {
            fn stdout(&self, text: &str) {
                self.0.lock().unwrap().push_str(text);
            }
        }
        let sink = OutSink::default();
        let task = Task::new(sink.clone());
        far.run(&[], &task).unwrap();
        assert_eq!(sink.0.lock().unwrap().as_str(), "engine = \"demo-progress\"\n");
    }

    #[test]
    fn abi11_export_import_write_actions_roundtrip() {
        let _lock = DEMO_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let far = loopback(demo_entry).unwrap();
        let g = far.open(Path::new("r")).unwrap();
        let s = EngineSettings::new();
        let loc = Loc::Path(PathBuf::from("ch_a.pimg"));
        let item = Item {
            name: "ch_a.pimg".into(),
            kind: crate::browse::ItemKind::File,
            size: 16,
            count: None,
            time: 0,
            loc: loc.clone(),
            tag: crate::browse::Tag::default(),
        };
        let exp = g.export_actions(&item, &s);
        let imp = g.import_actions(&item, &s);
        crate::browse::check_item_menu(&item, &g.item_tools(&item, &s), &exp, &imp).unwrap();
        assert_eq!(exp.len(), 1);
        assert_eq!(exp[0].id, crate::browse::action_id::EXPORT_PSD);
        assert_eq!(exp[0].role, crate::browse::ExportRole::Canonical);
        assert_eq!(exp[0].produces, crate::browse::Produces::Png);
        assert_eq!(exp[0].note, ".psd");
        assert_eq!(
            g.export_item(&loc, crate::browse::action_id::EXPORT_PSD, Path::new("out.psd"), &s, &Task::silent()).unwrap(),
            "export:psd:ch_a.pimg:out.psd"
        );

        assert_eq!(imp.len(), 1);
        assert_eq!(imp[0].id, crate::browse::action_id::IMPORT_PSD);
        assert_eq!(imp[0].kind, crate::browse::ImportKind::Replace);
        assert!(imp[0].danger);
        assert_eq!(
            g.import_item(&loc, crate::browse::action_id::IMPORT_PSD, Some(Path::new("in.psd")), &s, &Task::silent()).unwrap(),
            "import:import_psd:ch_a.pimg:in.psd"
        );
        assert_eq!(g.import_item(&loc, crate::browse::action_id::IMPORT_PSD, None, &s, &Task::silent()).unwrap(), "import:import_psd:ch_a.pimg:none");
        // 验证 `Call::blobs` 零拷贝负载往返（含非空与空负载）。
        assert_eq!(g.write_item(&loc, crate::browse::action_id::REPLACE_RAW, &[1, 2, 3, 4, 5], &s, &Task::silent()).unwrap(), "write:replace_raw:ch_a.pimg:5");
        assert_eq!(g.write_item(&loc, crate::browse::action_id::REPLACE_RAW, &[], &s, &Task::silent()).unwrap(), "write:replace_raw:ch_a.pimg:0");
    }

    #[test]
    fn handle_drop_releases_asynchronously_on_reaper_thread() {
        use std::sync::atomic::AtomicUsize;

        static RELEASED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn count_release(call: *const Call, out: *mut Reply) {
            // SAFETY: called through `Remote::call`.
            unsafe {
                serve(call, out, |i, _| {
                    if i.method == method::RELEASE {
                        RELEASED.fetch_add(1, Ordering::Relaxed);
                    }
                    Out::of(&())
                });
            }
        }
        static REAPER_API: Api = Api { size: size_of::<Api>() as u32, abi: ABI, call: count_release, free };
        // SAFETY: static table.
        let remote = unsafe { Remote::attach(&raw const REAPER_API) }.unwrap();
        let before = RELEASED.load(Ordering::Relaxed);
        let handles: Vec<Handle> = (1..=64).map(|id| Handle { remote, id }).collect();
        drop(handles);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while RELEASED.load(Ordering::Relaxed) < before + 64 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(RELEASED.load(Ordering::Relaxed), before + 64);
    }

    #[test]
    fn guest_task_throttles_cancel_and_batches_progress() {
        use std::sync::atomic::AtomicUsize;

        #[derive(Default)]
        struct CountSink {
            progress_calls: AtomicUsize,
            cancel_calls: AtomicUsize,
            last_done: AtomicU64,
            last_total: AtomicU64,
        }
        struct Fwd(Arc<CountSink>);
        impl crate::task::Sink for Fwd {
            fn progress(&self, done: u64, total: u64) {
                self.0.progress_calls.fetch_add(1, Ordering::Relaxed);
                self.0.last_done.store(done, Ordering::Relaxed);
                self.0.last_total.store(total, Ordering::Relaxed);
            }
            fn cancelled(&self) -> bool {
                self.0.cancel_calls.fetch_add(1, Ordering::Relaxed);
                false
            }
        }

        let _lock = DEMO_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let far = loopback(demo_entry).unwrap();
        let counts = Arc::new(CountSink::default());
        let task = Task::new(Fwd(counts.clone()));
        far.run(&["burst".into()], &task).unwrap();
        assert_eq!(counts.last_done.load(Ordering::Relaxed), 1000);
        assert_eq!(counts.last_total.load(Ordering::Relaxed), 1000);
        let p = counts.progress_calls.load(Ordering::Relaxed);
        let c = counts.cancel_calls.load(Ordering::Relaxed);
        assert!(p < 100, "expected batched progress FFI calls, got {p}");
        assert!(c <= 32, "expected throttled cancel FFI calls, got {c}");
    }

    mod erased {
        pub trait Ser {
            fn bytes(&self) -> Vec<u8>;
        }
        impl<T: serde::Serialize> Ser for T {
            fn bytes(&self) -> Vec<u8> {
                rmp_serde::to_vec_named(self).unwrap()
            }
        }
    }
}
