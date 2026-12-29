//! 插件侧桥接：将宿主调用分派给本 crate 的 [`Engine`]，并反向调用宿主完成任务进度上报、
//! 媒体解码与可执行文件特征扫描。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use anyhow::{Context as _, Result, bail, ensure};

use super::abi::{ABI, Api, Blob, Call, In, Out, Remote, Reply, To, free, serve};
use super::wire::{AudioOut, ContentOut, EngineInfo, Field, FrameOut, ItemOut, Kept, LocOut, LocRef, Opened, Sender, SupportTable, method};
use crate::browse::{Audio, AudioLoader, Edit, EngineLoc, EngineSettings, Frame, Item, LayerSource, Loc, MovieOpener, MovieSource, MovieStream};
use crate::engine::{Engine, Gallery, GalleryExport, Game};
use crate::log::{Line, Record};
use crate::media::VideoInfo;
use crate::pe::PeImage;
use crate::port::PortOptions;
use crate::task::{ItemError, Sink, Task};

/// 入口函数初始化后保存的宿主函数表与本插件编号。
static HOST: OnceLock<(Remote, u64)> = OnceLock::new();
static ENGINE: OnceLock<(&'static dyn Engine, &'static str)> = OnceLock::new();

/// 宿主通过句柄引用的插件侧对象表项。
#[derive(Clone)]
enum Object {
    Scene(Arc<dyn crate::scene::Source>),
    Game(Arc<dyn Game>),
    Gallery(Arc<dyn Gallery>),
    Loc(Arc<dyn EngineLoc>),
    Opener(MovieOpener),
    Loader(AudioLoader),
    Layers(Arc<dyn LayerSource>),
    Stream(Arc<Mutex<Box<dyn MovieStream>>>),
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static OBJECTS: OnceLock<Mutex<HashMap<u64, Object>>> = OnceLock::new();

fn objects() -> std::sync::MutexGuard<'static, HashMap<u64, Object>> {
    OBJECTS.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

fn keep(o: Object) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    objects().insert(id, o);
    id
}

fn object(id: u64) -> Result<Object> {
    objects().get(&id).cloned().context("stale plugin handle")
}

fn game(id: u64) -> Result<Arc<dyn Game>> {
    match object(id)? {
        Object::Game(g) => Ok(g),
        _ => bail!("not a game handle"),
    }
}

fn gallery(id: u64) -> Result<Arc<dyn Gallery>> {
    match object(id)? {
        Object::Gallery(g) => Ok(g),
        _ => bail!("not a gallery handle"),
    }
}

fn keep_movie(k: Kept) -> u64 {
    keep(match k {
        Kept::Scene(s) => Object::Scene(s),
        Kept::Opener(o) => Object::Opener(o),
        Kept::Loader(l) => Object::Loader(l),
        Kept::Layers(l) => Object::Layers(l),
    })
}

fn sender() -> Sender<'static> {
    Sender { blobs: Vec::new(), keep: &keep_movie }
}

// ------------------------------------------------------------ 插件 → 宿主

/// 向宿主发起回调。
fn host<A: serde::Serialize, R: serde::de::DeserializeOwned>(method: u32, task: u64, args: &A) -> Result<R> {
    let (remote, peer) = *HOST.get().context("no plugin host")?;
    remote.ask(To { method, target: 0, task, peer }, args)
}

const CANCEL_CHECK_INTERVAL: u64 = 256;
const CANCEL_POLL_MS: u64 = 16;
const PROGRESS_FLUSH_MS: u64 = 32;

/// 将宿主任务包装为插件侧 [`Sink`]（转发输出、进度与取消）。
struct HostTask {
    id: u64,
    started: Instant,
    cancelled: AtomicBool,
    cancel_checks: AtomicU64,
    last_cancel_ms: AtomicU64,
    pending_done: AtomicU64,
    pending_total: AtomicU64,
    progress_dirty: AtomicBool,
    last_progress_ms: AtomicU64,
}

impl HostTask {
    fn new(id: u64) -> Self {
        Self {
            id,
            started: Instant::now(),
            cancelled: AtomicBool::new(false),
            cancel_checks: AtomicU64::new(0),
            last_cancel_ms: AtomicU64::new(0),
            pending_done: AtomicU64::new(0),
            pending_total: AtomicU64::new(0),
            progress_dirty: AtomicBool::new(false),
            last_progress_ms: AtomicU64::new(0),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn flush_progress(&self) {
        if self.progress_dirty.swap(false, Ordering::AcqRel) {
            let done = self.pending_done.load(Ordering::Acquire);
            let total = self.pending_total.load(Ordering::Acquire);
            self.last_progress_ms.store(self.elapsed_ms(), Ordering::Relaxed);
            let _: Result<()> = host(method::TASK_PROGRESS, self.id, &(done, total));
        }
    }
}

impl Drop for HostTask {
    fn drop(&mut self) {
        self.flush_progress();
    }
}

impl Sink for HostTask {
    fn record(&self, r: &Record) {
        let _: Result<()> = host(method::TASK_RECORD, self.id, r);
    }

    fn stage(&self, title: &str, total: u64) {
        self.flush_progress();
        self.pending_done.store(0, Ordering::Release);
        self.pending_total.store(total, Ordering::Release);
        self.last_progress_ms.store(self.elapsed_ms(), Ordering::Relaxed);
        let _: Result<()> = host(method::TASK_STAGE, self.id, &(title, total));
    }

    fn progress(&self, done: u64, total: u64) {
        self.pending_done.fetch_max(done, Ordering::Release);
        self.pending_total.store(total, Ordering::Release);
        self.progress_dirty.store(true, Ordering::Release);
        let now = self.elapsed_ms();
        let last = self.last_progress_ms.load(Ordering::Relaxed);
        if (total > 0 && done >= total) || now.saturating_sub(last) >= PROGRESS_FLUSH_MS {
            self.flush_progress();
        }
    }

    fn detail(&self, text: &str) {
        self.flush_progress();
        let _: Result<()> = host(method::TASK_DETAIL, self.id, &text);
    }

    fn end_stage(&self, line: Option<&Line>) {
        self.flush_progress();
        let _: Result<()> = host(method::TASK_END, self.id, &line);
    }

    fn stdout(&self, text: &str) {
        let _: Result<()> = host(method::TASK_STDOUT, self.id, &text);
    }

    fn cancelled(&self) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        let n = self.cancel_checks.fetch_add(1, Ordering::Relaxed);
        let should_poll = if n.is_multiple_of(CANCEL_CHECK_INTERVAL) {
            true
        } else {
            let now = self.elapsed_ms();
            let last = self.last_cancel_ms.load(Ordering::Relaxed);
            now.saturating_sub(last) >= CANCEL_POLL_MS
        };
        if !should_poll {
            return false;
        }
        self.last_cancel_ms.store(self.elapsed_ms(), Ordering::Relaxed);
        // 无法询问宿主取消状态时主动停止，避免失控继续执行。
        let c = host(method::TASK_CANCELLED, self.id, &()).unwrap_or(true);
        if c {
            self.cancelled.store(true, Ordering::Release);
        }
        c
    }
}

/// 查询当前待识别可执行文件是否包含 `marker`（由宿主执行扫描）。
/// 与宿主通信失败时返回错误，进而触发识别失败（[`PeImage::fault`]）。
pub(crate) fn pe_has(marker: &[u8], overlay: bool) -> Result<bool> {
    host(method::PE_HAS, 0, &(serde_bytes::Bytes::new(marker), overlay))
}

/// 转发至宿主的媒体解码提供者。
struct HostMedia;

impl crate::media::Provider for HostMedia {
    fn decode_audio(&self, bytes: &[u8]) -> Result<(Audio, String)> {
        let (a, fmt, _) = self.decode_audio_inspect(bytes)?;
        Ok((a, fmt))
    }

    fn decode_hca(&self, bytes: &[u8], key: u64, subkey: u16) -> Result<(Audio, String)> {
        let (remote, peer) = *HOST.get().context("no plugin host")?;
        let a = remote.call(To { method: method::DECODE_HCA, peer, ..To::default() }, &(key, subkey), &[bytes]).0?;
        let (audio, format): (AudioOut, String) = a.get()?;
        Ok((audio.get(&a)?, format))
    }

    fn decode_audio_inspect(&self, bytes: &[u8]) -> Result<(Audio, String, Option<crate::inspect::InspectReport>)> {
        let (remote, peer) = *HOST.get().context("no plugin host")?;
        let a = remote.call(To { method: method::DECODE_AUDIO, peer, ..To::default() }, &(), &[bytes]).0?;
        let (audio, format, inspect): (AudioOut, String, Option<crate::inspect::InspectReport>) = a.get()?;
        Ok((audio.get(&a)?, format, inspect))
    }

    fn probe_video(&self, source: &MovieSource) -> Result<VideoInfo> {
        let (remote, peer) = *HOST.get().context("no plugin host")?;
        let mut s = sender();
        let movie = s.movie(source);
        let blobs: Vec<&[u8]> = s.blobs.iter().map(Blob::bytes).collect();
        remote.call(To { method: method::PROBE_VIDEO, peer, ..To::default() }, &movie, &blobs).0?.get()
    }

    fn video_frame(&self, source: &MovieSource, max_px: u32) -> Result<Frame> {
        let (remote, peer) = *HOST.get().context("no plugin host")?;
        let mut s = sender();
        let movie = s.movie(source);
        let blobs: Vec<&[u8]> = s.blobs.iter().map(Blob::bytes).collect();
        let a = remote.call(To { method: method::VIDEO_FRAME, peer, ..To::default() }, &(movie, max_px), &blobs).0?;
        let f: FrameOut = a.get()?;
        f.get(&a)
    }

    fn inspect_media(&self, name: &str, bytes: &[u8]) -> Result<Option<crate::inspect::InspectReport>> {
        let (remote, peer) = *HOST.get().context("no plugin host")?;
        let a = remote.call(To { method: method::INSPECT_MEDIA, peer, ..To::default() }, &name, &[bytes]).0?;
        a.get()
    }
}

// ------------------------------------------------------------ 宿主 → 插件

fn loc_out(l: &Loc) -> LocOut {
    match l {
        Loc::Path(p) => LocOut::Path(p.clone()),
        Loc::Engine(e) => LocOut::Engine {
            handle: keep(Object::Loc(e.clone())),
            key: e.key(),
            name: e.name(),
            file_name: e.file_name(),
            raw_name: e.raw_name(),
            container: e.is_container(),
            root: e.game_root(),
        },
    }
}

fn loc_in(l: LocRef) -> Result<Loc> {
    Ok(match l {
        LocRef::Path(p) => Loc::Path(p),
        LocRef::Handle(h) => match object(h)? {
            Object::Loc(l) => Loc::Engine(l),
            _ => bail!("not a location handle"),
        },
    })
}

fn items_out(list: Vec<Item>) -> Vec<ItemOut<LocOut>> {
    let one = |i: Item| ItemOut { loc: loc_out(&i.loc), name: i.name, kind: i.kind, size: i.size, count: i.count, time: i.time, tag: i.tag };
    list.into_iter().map(one).collect()
}

fn item_in(x: ItemOut<LocRef>) -> Result<Item> {
    Ok(Item { name: x.name, kind: x.kind, size: x.size, count: x.count, time: x.time, loc: loc_in(x.loc)?, tag: x.tag })
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn frames(list: Vec<Frame>) -> Result<Out> {
    let mut s = sender();
    let list = s.frames(list);
    Out::with(&list, s.blobs)
}

fn one_frame(f: Option<Frame>) -> Result<Out> {
    let mut s = sender();
    let f = f.map(|f| s.frame(f));
    Out::with(&f, s.blobs)
}

fn dispatch(i: &In<'_>, failed: &mut Vec<ItemError>) -> Result<Out> {
    // 同步全局语言标志，使插件内 rayon 等后台工作线程也能继承宿主界面语言，而不仅限当前 FFI 线程。
    crate::i18n::set_zh(i.zh);
    crate::i18n::with_zh(i.zh, || {
        let (engine, version) = *ENGINE.get().context("plugin not initialised")?;
        let task = if i.task == 0 { Task::silent() } else { Task::new(HostTask::new(i.task)) };
        let out = run(engine, version, i, &task);
        // 本次调用期间收集的单项失败随应答一并回传，调用本身失败时亦然。
        *failed = task.errors();
        out
    })
}

/// 将宿主打开的 `Game` 登记为句柄并返回其固定路径信息。
fn opened(g: Arc<dyn Game>) -> Result<Out> {
    let (root, work) = (g.root().to_path_buf(), g.work());
    Out::of(&Opened { handle: keep(Object::Game(g)), root, work })
}

fn run(engine: &'static dyn Engine, version: &str, i: &In<'_>, task: &Task) -> Result<Out> {
    match i.method {
        method::INFO => Out::of(&EngineInfo {
            id: engine.id().to_owned(),
            name: engine.name().to_owned(),
            version: version.to_owned(),
            subdirs: strings(engine.subdirs()),
            supersedes: engine.supersedes().map(str::to_owned),
        }),
        method::DESCRIPTION => Out::of(&engine.description()),
        method::PE_EVIDENCE => {
            let pe = PeImage::remote();
            let found = engine.pe_evidence(&pe);
            if let Some(f) = pe.fault() {
                bail!("{f}");
            }
            Out::of(&found)
        }
        method::LAYOUT => Out::of(&engine.layout_evidence(&i.args::<PathBuf>()?)?),
        method::LOCAL_LAYOUT => Out::of(&engine.local_layout_evidence(&i.args::<PathBuf>()?)?),
        method::OPEN => opened(engine.open_task(&i.args::<PathBuf>()?, task)?),
        method::SUPPORT => {
            let s = engine.support();
            Out::of(&SupportTable {
                archive: strings(&s.archive),
                audio: strings(&s.audio),
                image: strings(&s.image),
                script: strings(&s.script),
                video: strings(&s.video),
            })
        }
        method::SETTINGS => {
            let one = |f: crate::browse::SettingField| Field { key: f.key.to_owned(), title: f.title, note: f.note, kind: f.kind };
            Out::of(&engine.settings().into_iter().map(one).collect::<Vec<_>>())
        }
        method::RUN => {
            engine.run(&i.args::<Vec<String>>()?, task)?;
            Out::of(&())
        }
        method::HELP => Out::of(&engine.help()),
        method::MENU => Out::of(&engine.menu()),
        method::GAME_FIRST..=method::GAME_LAST => game_call(&*game(i.target)?, i, task),
        method::GALLERY_FIRST..=method::GALLERY_LAST => gallery_call(&*gallery(i.target)?, i, task),
        method::LOC_CACHE_KEY => match object(i.target)? {
            Object::Loc(l) => Out::of(&l.cache_key()),
            _ => bail!("not a location handle"),
        },
        method::LOC_READ => match object(i.target)? {
            Object::Loc(l) => Out::with(&(), vec![Blob::Bytes(l.read()?)]),
            _ => bail!("not a location handle"),
        },
        method::STREAM_OPEN => match object(i.target)? {
            Object::Opener(o) => Out::of(&keep(Object::Stream(Arc::new(Mutex::new(o()?))))),
            _ => bail!("not a movie handle"),
        },
        method::STREAM_READ | method::STREAM_SEEK => match object(i.target)? {
            Object::Stream(s) => {
                let mut s = s.lock().unwrap_or_else(PoisonError::into_inner);
                if i.method == method::STREAM_READ {
                    let mut buf = vec![0; i.args::<usize>()?.min(1 << 24)];
                    let n = s.read(&mut buf)?;
                    buf.truncate(n);
                    Out::with(&(), vec![Blob::Bytes(buf)])
                } else {
                    let (from, offset): (u8, i64) = i.args()?;
                    let at = match from {
                        0 => std::io::SeekFrom::Start(u64::try_from(offset).with_context(|| format!("seek to {offset}"))?),
                        1 => std::io::SeekFrom::Current(offset),
                        2 => std::io::SeekFrom::End(offset),
                        n => bail!("unknown seek origin {n}"),
                    };
                    Out::of(&s.seek(at)?)
                }
            }
            _ => bail!("not a stream handle"),
        },
        method::AUDIO_LOAD => match object(i.target)? {
            Object::Loader(l) => {
                let mut s = sender();
                let a = s.audio(&l()?);
                Out::with(&a, s.blobs)
            }
            _ => bail!("not a sound handle"),
        },
        method::LAYERS_COMPOSE => match object(i.target)? {
            Object::Layers(l) => one_frame(Some(l.compose(&i.args::<Vec<bool>>()?)?)),
            _ => bail!("not a layered picture handle"),
        },
        method::SCENE_SAMPLE => match object(i.target)? {
            Object::Scene(s) => {
                let request: crate::scene::Request = i.args()?;
                request.check()?;
                let sample = s.sample(request, task)?;
                sample.check()?;
                Out::of(&sample)
            }
            _ => bail!("not a procedural scene handle"),
        },
        method::SCENE_TEXTURE => match object(i.target)? {
            Object::Scene(s) => {
                let key: String = i.args()?;
                ensure!(key.len() <= 4096, "invalid scene texture key");
                let texture = s.texture(&key, task)?;
                let mut sender = sender();
                let frame = sender.frame(texture.frame);
                Out::with(&(frame, texture.sampling), sender.blobs)
            }
            _ => bail!("not a procedural scene handle"),
        },
        method::LAYERS_LAYER => match object(i.target)? {
            Object::Layers(l) => one_frame(Some(l.layer(i.args::<usize>()?)?)),
            _ => bail!("not a layered picture handle"),
        },
        method::RELEASE => {
            let gone = objects().remove(&i.target);
            // 在锁外 Drop：对象析构时可能级联释放其他句柄。
            drop(gone);
            Out::of(&())
        }
        n => bail!("unknown plugin method {n}"),
    }
}

fn game_call(g: &dyn Game, i: &In<'_>, task: &Task) -> Result<Out> {
    match i.method {
        method::CHILDREN => {
            let (loc, settings): (LocRef, EngineSettings) = i.args()?;
            Out::of(&items_out(g.children_task(&loc_in(loc)?, &settings, task)?))
        }
        method::IS_ARCHIVE => Out::of(&g.is_archive(&i.args::<PathBuf>()?)),
        method::LOAD => {
            let (loc, settings): (LocRef, EngineSettings) = i.args()?;
            let mut s = sender();
            let c: ContentOut = s.content(g.load(&loc_in(loc)?, &settings, task)?);
            Out::with(&c, s.blobs)
        }
        method::TOOLS => Out::of(&g.tools(&i.args::<EngineSettings>()?)),
        method::ITEM_TOOLS => {
            let (x, settings): (ItemOut<LocRef>, EngineSettings) = i.args()?;
            Out::of(&g.item_tools(&item_in(x)?, &settings))
        }
        method::SEARCH_TEXT => {
            let (x, settings): (ItemOut<LocRef>, EngineSettings) = i.args()?;
            Out::of(&g.search_text(&item_in(x)?, &settings, task)?)
        }
        method::ANALYZE => Out::of(&g.analyze()),
        method::LATER_TITLE => Out::of(&g.background_title()),
        method::LATER => Out::of(&g.background(task)?),
        method::REVISION => Out::of(&g.revision()),
        method::MENU_CHOICES => {
            let (source, work): (String, PathBuf) = i.args()?;
            Out::of(&g.menu_choices(&source, &work)?)
        }
        method::REBUILD => {
            let (edit, text, settings): (Edit, String, EngineSettings) = i.args()?;
            Out::of(&g.rebuild(&edit, &text, &settings, task)?)
        }
        method::GALLERY => {
            let found = g.gallery(&i.args::<EngineSettings>()?, task)?;
            Out::of(&found.map(|v| keep(Object::Gallery(v))))
        }
        method::EXPORT_PORT => {
            let (out, options, settings): (PathBuf, PortOptions, EngineSettings) = i.args()?;
            Out::of(&g.export_port(&out, &options, &settings, task)?)
        }
        method::EXPORT_ACTIONS => {
            let (x, settings): (ItemOut<LocRef>, EngineSettings) = i.args()?;
            Out::of(&g.export_actions(&item_in(x)?, &settings))
        }
        method::EXPORT_ITEM => {
            let (loc, action_id, dest, settings): (LocRef, String, PathBuf, EngineSettings) = i.args()?;
            Out::of(&g.export_item(&loc_in(loc)?, &action_id, &dest, &settings, task)?)
        }
        method::IMPORT_ACTIONS => {
            let (x, settings): (ItemOut<LocRef>, EngineSettings) = i.args()?;
            Out::of(&g.import_actions(&item_in(x)?, &settings))
        }
        method::IMPORT_ITEM => {
            let (loc, action_id, source, settings): (LocRef, String, Option<PathBuf>, EngineSettings) = i.args()?;
            Out::of(&g.import_item(&loc_in(loc)?, &action_id, source.as_deref(), &settings, task)?)
        }
        method::WRITE_ITEM => {
            let (loc, action_id, settings): (LocRef, String, EngineSettings) = i.args()?;
            Out::of(&g.write_item(&loc_in(loc)?, &action_id, i.blob(0)?, &settings, task)?)
        }
        n => bail!("unknown plugin method {n}"),
    }
}

fn gallery_call(v: &dyn Gallery, i: &In<'_>, task: &Task) -> Result<Out> {
    match i.method {
        method::INDEX => Out::of(&v.index()),
        method::VARIANTS => Out::of(&v.variants(&i.args::<String>()?)),
        method::RENDER => {
            let (item, variant): (String, String) = i.args()?;
            frames(v.render(&item, &variant, task)?)
        }
        method::BACKGROUNDS => Out::of(&v.backgrounds()),
        method::BACKGROUND => one_frame(v.background(&i.args::<String>()?)?),
        method::EXPORT => {
            let (items, out, trim, background): (Vec<(String, String)>, PathBuf, bool, Option<FrameOut>) = i.args()?;
            let background = background.map(|f| f.get(i)).transpose()?;
            Out::of(&v.export_with(&items, &out, &GalleryExport { trim, background }, task)?)
        }
        method::GALLERY_INFO => {
            let (item, variant): (String, String) = i.args()?;
            Out::of(&v.info(&item, &variant))
        }
        method::FACETS => Out::of(&v.facets(&i.args::<String>()?)),
        method::FACETS_WITH => {
            let (item, selected): (String, BTreeMap<String, String>) = i.args()?;
            Out::of(&v.facets_with(&item, &selected))
        }
        method::VARIANTS_WITH => {
            let (item, facets): (String, BTreeMap<String, String>) = i.args()?;
            Out::of(&v.variants_with(&item, &facets))
        }
        method::LAYER_IMAGE => {
            let (item, variant, layer): (String, String, usize) = i.args()?;
            one_frame(v.layer_image(&item, &variant, layer)?)
        }
        method::GALLERY_STAMP => Out::of(&v.stamp()),
        method::GALLERY_LAYERED => {
            let (item, variant): (String, String) = i.args()?;
            let mut s = sender();
            let l = v.layered(&item, &variant)?.map(|l| s.layered(l));
            Out::with(&l, s.blobs)
        }
        method::GALLERY_MEDIA => {
            let (item, variant): (String, String) = i.args()?;
            let mut s = sender();
            let m = v.media(&item, &variant, task)?.map(|m| s.gallery_media(m));
            Out::with(&m, s.blobs)
        }
        method::GALLERY_THUMB => {
            let (item, variant, max_px): (String, String, u32) = i.args()?;
            one_frame(v.thumb(&item, &variant, max_px)?)
        }
        n => bail!("unknown plugin method {n}"),
    }
}

unsafe extern "C" fn call(c: *const Call, out: *mut Reply) {
    // SAFETY: the host calls this through `Remote::call`.
    unsafe { serve(c, out, dispatch) };
}

static API: Api = Api { size: size_of::<Api>() as u32, abi: ABI, call, free };

/// 导出入口函数的实现主体（见 [`register_engine!`](crate::register_engine)）。
///
/// # Safety
/// `host` 必须为有效的宿主函数表指针，且在整个进程生命周期内保持有效。
#[must_use]
pub unsafe fn entry(engine: &'static dyn Engine, version: &'static str, host: *const Api, peer: u64) -> *const Api {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: promised by the caller; `Remote::attach` rejects null pointers and checks `api.size == size_of::<Api>() as u32`.
        let Ok(remote) = (unsafe { Remote::attach(host) }) else { return std::ptr::null() };
        std::hint::black_box(super::mark());
        let _ = ENGINE.set((engine, version));
        if remote.abi() == ABI && HOST.set((remote, peer)).is_ok() {
            crate::media::set_provider(Box::new(HostMedia));
        }
        &raw const API
    }))
    .unwrap_or(std::ptr::null())
}
