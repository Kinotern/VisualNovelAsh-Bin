//! 插件边界线协议消息：方法编号定义，以及无法直接跨边界传输类型
//! （位置、视频、图像、音频）的线上传输结构；纯数据结构直接原样序列化。

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::abi::{Answer, Blob, In, samples};
use crate::browse::{Animation, Audio, Body, Content, Edit, Frame, ItemKind, LayerInfo, MovieSource, SettingKind, Table};
use crate::tree::Tree;

/// 方法编号表（同版本严格匹配，随 ABI 同步编号）。
pub mod method {
    // 引擎级方法（target = 0）。
    pub const INFO: u32 = 1;
    pub const DESCRIPTION: u32 = 2;
    pub const PE_EVIDENCE: u32 = 3;
    pub const LAYOUT: u32 = 4;
    /// 打开游戏，带任务（阶段、进度、细节、取消）。
    pub const OPEN: u32 = 5;
    pub const SUPPORT: u32 = 6;
    pub const SETTINGS: u32 = 7;
    pub const RUN: u32 = 8;
    pub const HELP: u32 = 9;
    pub const MENU: u32 = 10;
    pub const LOCAL_LAYOUT: u32 = 11;
    // 游戏实例方法。
    /// 列出，带任务（建合并视图、读 exe 的列表报进度、能取消）。
    pub const CHILDREN: u32 = 20;
    pub const IS_ARCHIVE: u32 = 21;
    pub const LOAD: u32 = 22;
    pub const TOOLS: u32 = 23;
    pub const ITEM_TOOLS: u32 = 24;
    pub const ANALYZE: u32 = 25;
    pub const MENU_CHOICES: u32 = 26;
    pub const REBUILD: u32 = 27;
    pub const GALLERY: u32 = 28;
    pub const EXPORT_PORT: u32 = 29;
    /// 全局搜索：一项可以搜的文字（`Game::search_text`）。
    pub const SEARCH_TEXT: u32 = 30;
    /// 打开后在后台做的事：标题（`Game::background_title`）、做（带任务）、列出内容的版本（`Game::revision`）。
    pub const LATER_TITLE: u32 = 31;
    pub const LATER: u32 = 32;
    pub const REVISION: u32 = 33;
    /// 单项导出动作列表与执行（`Game::export_actions`、`Game::export_item`）。
    pub const EXPORT_ACTIONS: u32 = 34;
    pub const EXPORT_ITEM: u32 = 35;
    /// 单项导入 / 替换动作列表与执行（`Game::import_actions`、`Game::import_item`）。
    pub const IMPORT_ACTIONS: u32 = 36;
    pub const IMPORT_ITEM: u32 = 37;
    /// 直接用内存字节负载回写成员（`Game::write_item`）。
    pub const WRITE_ITEM: u32 = 38;
    pub const GAME_FIRST: u32 = CHILDREN;
    pub const GAME_LAST: u32 = WRITE_ITEM;
    // 立绘 / CG 图库方法。
    pub const INDEX: u32 = 40;
    pub const VARIANTS: u32 = 41;
    pub const RENDER: u32 = 42;
    pub const BACKGROUNDS: u32 = 43;
    pub const BACKGROUND: u32 = 44;
    pub const EXPORT: u32 = 45;
    pub const GALLERY_INFO: u32 = 46;
    pub const FACETS: u32 = 47;
    pub const VARIANTS_WITH: u32 = 48;
    pub const LAYER_IMAGE: u32 = 49;
    /// `Gallery::stamp`.
    pub const GALLERY_STAMP: u32 = 50;
    /// `Gallery::layered`：以分层图形式返回单个差分（`Option<LayeredOut>`）。
    pub const GALLERY_LAYERED: u32 = 51;
    /// `Gallery::media`：以富媒体载体返回单个差分（`Option<GalleryMediaOut>`）。
    pub const GALLERY_MEDIA: u32 = 52;
    /// `Gallery::thumb`：生成单帧缩略图（`Option<FrameOut>`）。
    pub const GALLERY_THUMB: u32 = 53;
    pub const FACETS_WITH: u32 = 54;
    pub const GALLERY_FIRST: u32 = INDEX;
    pub const GALLERY_LAST: u32 = FACETS_WITH;
    // 位置句柄方法。
    pub const LOC_CACHE_KEY: u32 = 60;
    pub const LOC_READ: u32 = 61;
    // 视频流与配乐加载方法。
    pub const STREAM_OPEN: u32 = 70;
    pub const STREAM_READ: u32 = 71;
    pub const STREAM_SEEK: u32 = 72;
    pub const AUDIO_LOAD: u32 = 73;
    // 分层图（目标是 `LayeredOut::source` 的句柄）：按显隐合成、取一层的像素。
    pub const LAYERS_COMPOSE: u32 = 74;
    pub const LAYERS_LAYER: u32 = 75;
    pub const SCENE_SAMPLE: u32 = 76;
    pub const SCENE_TEXTURE: u32 = 77;
    /// 释放对端持有的对象句柄。
    pub const RELEASE: u32 = 80;
    // 插件 → 宿主回调。
    pub const TASK_STAGE: u32 = 101;
    pub const TASK_PROGRESS: u32 = 102;
    pub const TASK_CANCELLED: u32 = 103;
    /// 上报 `crate::log` 结构化记录（单行、折叠组、键值块、表格）。
    pub const TASK_RECORD: u32 = 104;
    /// 阶段结束：`Option<Line>`（汇总结果行）。
    pub const TASK_END: u32 = 105;
    /// 当前运行阶段细节（`String`：处理对象名或实时计数）。
    pub const TASK_DETAIL: u32 = 106;
    /// 原始机器可读 stdout 输出（`String`）。
    pub const TASK_STDOUT: u32 = 107;
    pub const PE_HAS: u32 = 110;
    pub const DECODE_AUDIO: u32 = 111;
    pub const PROBE_VIDEO: u32 = 112;
    pub const INSPECT_MEDIA: u32 = 113;
    pub const VIDEO_FRAME: u32 = 114;
    pub const DECODE_HCA: u32 = 115;
}

#[derive(Serialize, Deserialize)]
pub struct EngineInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub subdirs: Vec<String>,
    pub supersedes: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct SupportTable {
    pub archive: Vec<String>,
    pub audio: Vec<String>,
    pub image: Vec<String>,
    pub script: Vec<String>,
    pub video: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Field {
    pub key: String,
    pub title: String,
    pub note: String,
    pub kind: SettingKind,
}

#[derive(Serialize, Deserialize)]
pub struct Opened {
    pub handle: u64,
    pub root: PathBuf,
    pub work: PathBuf,
}

/// 回传给原插件的位置引用。
#[derive(Serialize, Deserialize)]
pub enum LocRef {
    Path(PathBuf),
    Handle(u64),
}

/// 插件创建的位置信息，随带不变元数据以减少往返查询。
#[derive(Serialize, Deserialize)]
pub enum LocOut {
    Path(PathBuf),
    Engine { handle: u64, key: String, name: String, file_name: String, raw_name: String, container: bool, root: Option<PathBuf> },
}

#[derive(Serialize, Deserialize)]
pub struct ItemOut<L> {
    pub name: String,
    pub kind: ItemKind,
    pub size: u64,
    pub count: Option<usize>,
    pub time: i64,
    pub loc: L,
    pub tag: crate::browse::Tag,
}

/// 图像帧线上传输格式（像素字节通过 blob 传递）。
#[derive(Serialize, Deserialize)]
pub struct FrameOut {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub delay_ms: u32,
    pub pixels: u32,
}

/// 音频线上传输格式（每个声道作为独立 blob 传递）。
#[derive(Serialize, Deserialize)]
pub struct AudioOut {
    pub rate: u32,
    pub loop_range: Option<(u64, u64)>,
    pub channels: Vec<u32>,
}

#[derive(Serialize, Deserialize)]
pub struct ScoreOut {
    pub label: String,
    pub places: Vec<String>,
    pub looping: bool,
    pub loader: u64,
}

#[derive(Serialize, Deserialize)]
pub enum MovieOut {
    File(PathBuf),
    Range { path: PathBuf, offset: u64, len: u64 },
    Bytes(u32),
    Open(u64),
    WithAudio { video: Box<MovieOut>, audio: AudioOut, looping: bool },
    Scored { video: Box<MovieOut>, scores: Vec<ScoreOut> },
}

/// 分层图：合成图是一个 blob，重新合成、取单层经 `source` 句柄回到插件。
#[derive(Serialize, Deserialize)]
pub struct LayeredOut {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<LayerInfo>,
    pub composite: FrameOut,
    pub source: u64,
    pub export_dir: Option<PathBuf>,
}

/// Live2D 模型包：包字节作为 blob 传输。
#[derive(Serialize, Deserialize)]
pub struct Live2dOut {
    pub bytes: u32,
    pub mosaic_tag: Option<String>,
    pub mosaic_cell: f32,
    pub premultiplied: bool,
    pub export_dir: Option<PathBuf>,
}

/// Packed native-endian 5*f32 vertices and 3*u32 faces. The DLL and
/// host run on the same machine. Pixel payloads also bypass MessagePack.
#[derive(Serialize, Deserialize)]
pub struct MeshOut {
    pub environment: crate::browse::mesh::Environment,
    pub viewpoints: Vec<crate::browse::mesh::Viewpoint>,
    pub layout: Option<crate::browse::mesh::LayoutSelect>,
    pub vertices: u32,
    pub faces: u32,
    pub sections: Vec<crate::browse::mesh::Section>,
    pub textures: Vec<(String, FrameOut)>,
    pub scene: bool,
}
#[derive(Serialize, Deserialize)]
pub enum BodyOut {
    Mesh(MeshOut),
    Image(Vec<FrameOut>),
    Layered(LayeredOut),
    Live2d(Live2dOut),
    Animation { frames: Vec<FrameOut>, anim: Animation, audio: Option<AudioOut> },
    Audio(AudioOut),
    Text { lines: Vec<String>, table: Option<Table>, tree: Option<Tree>, syntax: crate::browse::TextSyntax },
    Video(MovieOut),
    Info(Vec<String>),
}

/// [`crate::engine::GalleryMedia`] 的线上传输结构。
#[derive(Serialize, Deserialize)]
pub enum GalleryMediaOut {
    Scene { size: [u32; 2], fps: u32, source: u64 },
    Layered(LayeredOut),
    Live2d { live2d: Live2dOut, motion: Option<String> },
    Animation { frames: Vec<FrameOut>, anim: Animation, audio: Option<AudioOut> },
    Video(MovieOut),
}

#[derive(Serialize, Deserialize)]
pub struct ContentOut {
    pub key: String,
    pub name: String,
    pub bytes: u32,
    pub info: String,
    pub notes: Vec<String>,
    pub body: BodyOut,
    pub edit: Option<Edit>,
    /// 拼合差分的整图（`Content::merged`）。
    pub merged: Option<Box<MergedOut>>,
    /// 文本 / 脚本 update 相对原版的行级差异（`Content::diff`）。
    pub diff: Option<Box<crate::diff::TextDiff>>,
    /// 结构化媒体检视报告（`Content::inspect`）。
    pub inspect: Option<Box<crate::inspect::InspectReport>>,
}

#[derive(Serialize, Deserialize)]
pub struct MergedOut {
    pub info: String,
    pub notes: Vec<String>,
    pub body: BodyOut,
}

/// 出站消息收集器：管理旁路 blob 与为消息创建的句柄。
pub struct Sender<'a> {
    pub blobs: Vec<Blob>,
    /// 为视频打开器 / 音频加载器 / 分层图来源分配句柄（仅插件侧使用）。
    pub keep: &'a dyn Fn(Kept) -> u64,
}

/// 消息中需由插件侧保活的资源对象。
pub enum Kept {
    Scene(Arc<dyn crate::scene::Source>),
    Opener(crate::browse::MovieOpener),
    Loader(crate::browse::AudioLoader),
    Layers(Arc<dyn crate::browse::LayerSource>),
}

impl Sender<'_> {
    fn blob(&mut self, b: Blob) -> u32 {
        self.blobs.push(b);
        u32::try_from(self.blobs.len() - 1).unwrap_or(u32::MAX)
    }

    pub fn frame(&mut self, f: Frame) -> FrameOut {
        FrameOut { width: f.width, height: f.height, channels: f.channels, delay_ms: f.delay_ms, pixels: self.blob(Blob::Bytes(f.pixels)) }
    }

    pub fn frames(&mut self, f: Vec<Frame>) -> Vec<FrameOut> {
        f.into_iter().map(|f| self.frame(f)).collect()
    }

    pub fn audio(&mut self, a: &Arc<Audio>) -> AudioOut {
        let channels = (0..a.channels.len()).map(|n| self.blob(Blob::Samples(a.clone(), n))).collect();
        AudioOut { rate: a.rate, loop_range: a.loop_range, channels }
    }

    pub fn movie(&mut self, m: &MovieSource) -> MovieOut {
        match m {
            MovieSource::File(p) => MovieOut::File(p.clone()),
            MovieSource::Range { path, offset, len } => MovieOut::Range { path: path.clone(), offset: *offset, len: *len },
            MovieSource::Bytes(b) => MovieOut::Bytes(self.blob(Blob::Shared(b.clone()))),
            MovieSource::Open(o) => MovieOut::Open((self.keep)(Kept::Opener(o.clone()))),
            MovieSource::WithAudio { video, audio, looping } => {
                MovieOut::WithAudio { video: Box::new(self.movie(video)), audio: self.audio(audio), looping: *looping }
            }
            MovieSource::Scored { video, scores } => MovieOut::Scored {
                video: Box::new(self.movie(video)),
                scores: scores
                    .iter()
                    .map(|s| ScoreOut {
                        label: s.label.clone(),
                        places: s.places.clone(),
                        looping: s.looping,
                        loader: (self.keep)(Kept::Loader(s.audio.clone())),
                    })
                    .collect(),
            },
        }
    }

    pub fn content(&mut self, c: Content) -> ContentOut {
        let body = self.body(c.body);
        let merged = c.merged.map(|m| Box::new(MergedOut { info: m.info, notes: m.notes, body: self.body(m.body) }));
        ContentOut {
            key: c.key,
            name: c.name,
            bytes: self.blob(Blob::Shared(c.bytes)),
            info: c.info,
            notes: c.notes,
            body,
            edit: c.edit,
            merged,
            diff: c.diff,
            inspect: c.inspect,
        }
    }

    /// 分层图：合成图进 blob，来源留成句柄。
    pub fn gallery_media(&mut self, m: crate::engine::GalleryMedia) -> GalleryMediaOut {
        match m {
            crate::engine::GalleryMedia::Scene(s) => GalleryMediaOut::Scene { size: s.size, fps: s.fps, source: (self.keep)(Kept::Scene(s.source)) },
            crate::engine::GalleryMedia::Layered(l) => GalleryMediaOut::Layered(self.layered(l)),
            crate::engine::GalleryMedia::Live2d { live2d, motion } => GalleryMediaOut::Live2d {
                live2d: Live2dOut {
                    bytes: self.blob(Blob::Shared(live2d.bytes)),
                    mosaic_tag: live2d.mosaic_tag,
                    mosaic_cell: live2d.mosaic_cell,
                    premultiplied: live2d.premultiplied,
                    export_dir: live2d.export_dir,
                },
                motion,
            },
            crate::engine::GalleryMedia::Animation { frames, mut anim } => {
                GalleryMediaOut::Animation { audio: anim.audio.take().map(|a| self.audio(&a)), frames: self.frames(frames), anim }
            }
            crate::engine::GalleryMedia::Video(v) => GalleryMediaOut::Video(self.movie(&v)),
        }
    }

    pub fn layered(&mut self, l: crate::browse::Layered) -> LayeredOut {
        LayeredOut {
            width: l.width,
            height: l.height,
            layers: l.layers,
            composite: self.frame(l.composite),
            source: (self.keep)(Kept::Layers(l.source)),
            export_dir: l.export_dir,
        }
    }

    fn body(&mut self, body: Body) -> BodyOut {
        match body {
            Body::Mesh(m) => {
                let vertices = self.blob(Blob::MeshVertices(m.clone()));
                let faces = self.blob(Blob::MeshFaces(m.clone()));
                let textures = m
                    .textures
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        (
                            t.name.clone(),
                            FrameOut { width: t.width, height: t.height, channels: 4, delay_ms: 0, pixels: self.blob(Blob::MeshTexture(m.clone(), i)) },
                        )
                    })
                    .collect();
                BodyOut::Mesh(MeshOut {
                    vertices,
                    faces,
                    sections: m.sections.clone(),
                    textures,
                    scene: m.scene,
                    environment: m.environment.clone(),
                    viewpoints: m.viewpoints.clone(),
                    layout: m.layout.clone(),
                })
            }
            Body::Image(f) => BodyOut::Image(self.frames(f)),
            Body::Layered(l) => BodyOut::Layered(self.layered(l)),
            Body::Live2d(l) => BodyOut::Live2d(Live2dOut {
                bytes: self.blob(Blob::Shared(l.bytes)),
                mosaic_tag: l.mosaic_tag,
                mosaic_cell: l.mosaic_cell,
                premultiplied: l.premultiplied,
                export_dir: l.export_dir,
            }),
            Body::Animation { frames, mut anim } => BodyOut::Animation { audio: anim.audio.take().map(|a| self.audio(&a)), frames: self.frames(frames), anim },
            Body::Audio(a) => BodyOut::Audio(self.audio(&a)),
            Body::Text { lines, table, tree, syntax } => BodyOut::Text { lines, table, tree: tree.map(Arc::unwrap_or_clone), syntax },
            Body::Video(m) => BodyOut::Video(self.movie(&m)),
            Body::Info(l) => BodyOut::Info(l),
        }
    }
}

/// 入站消息的旁路 blob 访问接口。
pub trait Blobs {
    fn blob(&self, i: u32) -> Result<&[u8]>;
}

impl Blobs for Answer {
    fn blob(&self, i: u32) -> Result<&[u8]> {
        Answer::blob(self, i)
    }
}

impl Blobs for In<'_> {
    fn blob(&self, i: u32) -> Result<&[u8]> {
        In::blob(self, i)
    }
}

impl FrameOut {
    pub fn get(self, b: &dyn Blobs) -> Result<Frame> {
        let pixels = b.blob(self.pixels)?.to_vec();
        let f = Frame { width: self.width, height: self.height, channels: self.channels, pixels, delay_ms: self.delay_ms };
        f.check()?;
        Ok(f)
    }
}

impl AudioOut {
    pub fn get(self, b: &dyn Blobs) -> Result<Audio> {
        let channels = self.channels.into_iter().map(|c| samples(b.blob(c)?)).collect::<Result<_>>()?;
        Ok(Audio { rate: self.rate, channels, loop_range: self.loop_range })
    }
}
