//! BISHOP 资源浏览与预览后端：实现 [`vnab_core::engine::Game`]。
//!
//! - `virtual_paths = true`：呈现引擎原生 8 槽虚拟目录（`graphics` / `movie` / `bgm` / `bgs` / `voice` / `se` /
//!   `define` / `embed`）并保留根目录未合并文件（`bsxx.dat` / `bsxx.cfg` / `bsxx.ini` / `cg.dat` / `scene.dat` /
//!   `save/` 等），自动隐藏已合并的 `.bsa` / `.mod` 封包与散目录，避免重复；
//! - `virtual_paths = false`：呈现原始磁盘目录并按封包内原始 `>dir` 目录树展开 `.bsa` / `.mod`；
//! - 支持 BSG、BSS-Composition（`Body::Layered` 图层面板）、`.link` 别名解析、Ogg Vorbis、MPEG、
//!   `bsxx.dat` 反汇编大纲、`define.bsa` UTF-8 布局、`cg.dat` / `scene.dat` / `bsxx.cfg` / `bsxx.ini`
//!   及 `save/no*` 缩略图与 MD5 匹配状态预览。

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{
    Body, Content, Edit, EngineLoc, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, Merged, MovieSource, Origin, Produces, Table,
    TableKind, Tag, Tool, action_id, info_line, prop, virtual_paths, words,
};
use vnab_core::diff::diff_lines;
use vnab_core::encoding::{self, Codepage};
use vnab_core::engine::{Engine, Gallery, Game};
use vnab_core::log::{Cat, Line, items, secs, size};
use vnab_core::workplace::{self, ARCHIVE_OUT, ARCHIVE_UNPACK, AUDIO_RAW, PIC_NEW, PIC_PNG, Text};
use vnab_kit::incremental::{atomic_write, base_archive, record_base_stamp};
use vnab_kit::preview::{kv_rows, video_body_inspect};

use crate::bsa::{self, Archive};
use crate::bsg;
use crate::bsx::{self, BsxScript};
use crate::cmd::archive_folder_name;
use crate::data::{self, BsxxIni, CgDat, CommonSave, SaveSlot};
use crate::game::{BishopData, VfsEntry, VfsOrigin, VfsSlot, is_save_slot_name, quick_media};
use crate::msg;
use crate::viewer::BishopGallery;

// ============================================================================
// EngineLoc 定义（原始封包树 + 虚拟路径 VFS 树）
// ============================================================================

/// 原始封包内的单个文件成员位置。
#[derive(Debug)]
pub struct BsaMemberLoc {
    pub root: PathBuf,
    pub archive_key: String,
    pub archive: Arc<Archive>,
    pub index: usize,
}

impl BsaMemberLoc {
    fn entry(&self) -> Option<&bsa::Entry> {
        self.archive.entries.get(self.index)
    }
}

impl EngineLoc for BsaMemberLoc {
    fn key(&self) -> String {
        let p = self.entry().map_or("", |e| e.path.as_str());
        format!("bishop:arc:{}::{}::{p}", self.archive.path.display(), self.index)
    }

    fn name(&self) -> String {
        let p = self.entry().map_or("", |e| e.path.as_str());
        format!("{}\\{}", self.archive_key, p.replace('/', "\\"))
    }

    fn file_name(&self) -> String {
        self.entry().map_or_else(String::new, |e| e.file_name.clone())
    }

    fn is_container(&self) -> bool {
        false
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        self.archive.read_raw(self.index)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 原始封包内的子目录位置（还原 `>dir` 目录栈）。
#[derive(Debug)]
pub struct BsaDirLoc {
    pub root: PathBuf,
    pub archive_key: String,
    pub archive: Arc<Archive>,
    /// 以 `/` 分隔的相对目录前缀（不含首尾 `/`）。
    pub prefix: String,
}

impl EngineLoc for BsaDirLoc {
    fn key(&self) -> String {
        format!("bishop:arcdir:{}::{}", self.archive.path.display(), self.prefix)
    }

    fn name(&self) -> String {
        format!("{}\\{}", self.archive_key, self.prefix.replace('/', "\\"))
    }

    fn file_name(&self) -> String {
        self.prefix.rsplit('/').next().unwrap_or(&self.prefix).to_owned()
    }

    fn is_container(&self) -> bool {
        true
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        bail!("{}", tr!("封包目录不能作为文件读取", "Archive directory cannot be read as a file"))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 虚拟路径模式下的 8 槽目录或子目录位置。
#[derive(Debug)]
pub struct VfsDirLoc {
    pub root: PathBuf,
    pub slot: VfsSlot,
    /// 槽内相对子目录（根槽为空字符串）。
    pub prefix: String,
}

impl EngineLoc for VfsDirLoc {
    fn key(&self) -> String {
        if self.prefix.is_empty() {
            format!("bishop:vfs:{}::{}", self.root.display(), self.slot.name())
        } else {
            format!("bishop:vfs:{}::{}/{}", self.root.display(), self.slot.name(), self.prefix)
        }
    }

    fn name(&self) -> String {
        if self.prefix.is_empty() { self.slot.name().to_owned() } else { format!("{}\\{}", self.slot.name(), self.prefix.replace('/', "\\")) }
    }

    fn file_name(&self) -> String {
        if self.prefix.is_empty() { self.slot.name().to_owned() } else { self.prefix.rsplit('/').next().unwrap_or(&self.prefix).to_owned() }
    }

    fn is_container(&self) -> bool {
        true
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        bail!("{}", tr!("虚拟目录不能作为文件读取", "Virtual directory cannot be read as a file"))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 虚拟路径模式下经 4 段 VFS 决议后的单个资源条目位置。
#[derive(Debug)]
pub struct VfsFileLoc {
    pub root: PathBuf,
    pub slot: VfsSlot,
    pub vfs_key: String,
    pub display_name: String,
    pub data: Arc<BishopData>,
}

impl EngineLoc for VfsFileLoc {
    fn key(&self) -> String {
        format!("bishop:vfsfile:{}::{}::{}", self.root.display(), self.slot.name(), self.vfs_key)
    }

    fn name(&self) -> String {
        format!("{}\\{}", self.slot.name(), self.display_name.replace('/', "\\"))
    }

    fn file_name(&self) -> String {
        self.display_name.rsplit('/').next().unwrap_or(&self.display_name).to_owned()
    }

    fn is_container(&self) -> bool {
        false
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        let entry = self
            .data
            .lookup(self.slot, &self.vfs_key)
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("VFS 条目不存在：{}/{}", "VFS entry not found: {}/{}", self.slot.name(), self.vfs_key)))?;
        self.data.read_origin(&entry.active)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ============================================================================
// BishopGame
// ============================================================================

/// 已打开的 BISHOP 游戏实例。
pub struct BishopGame {
    pub data: Arc<BishopData>,
    gallery_cache: Mutex<Option<Arc<BishopGallery>>>,
}

/// 构造打开游戏后的 `读取` 汇总行：`N 封包 · M 成员[（K update）]`。
#[must_use]
pub fn opened_line(data: &BishopData) -> Line {
    let members: usize = data.archives.iter().map(|(_, a)| a.entries.len()).sum();
    let updates = data.total_updated_members();
    let base = format!("{} · {}", crate::cmd::qty(data.archives.len(), "封包", "archives"), crate::cmd::qty(members, "成员", "members"));
    let text = if updates > 0 { trf!("{base}（{}）", "{base} ({})", crate::cmd::qty(updates, "update", "updates")) } else { base };
    if data.archives.is_empty() && !data.meta.has_bsxx { Line::warn(Cat::Read, text) } else { Line::ok(Cat::Read, text) }
}

impl BishopGame {
    /// 打开游戏目录。
    pub fn open(root: &Path) -> Result<Self> {
        let data = Arc::new(BishopData::open(root.to_path_buf(), None)?);
        Ok(Self { data, gallery_cache: Mutex::new(None) })
    }

    /// 带任务进度打开游戏目录。
    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        let started = std::time::Instant::now();
        let data = Arc::new(BishopData::open(root.to_path_buf(), Some(task))?);
        task.put(opened_line(&data).value(secs(started.elapsed().as_secs_f64())));
        Ok(Self { data, gallery_cache: Mutex::new(None) })
    }

    fn list_archive_dir(&self, archive_key: &str, archive: &Arc<Archive>, prefix: &str) -> Vec<Item> {
        let mut subdirs: BTreeMap<String, usize> = BTreeMap::new();
        let mut files: Vec<Item> = Vec::new();
        let norm_prefix = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };

        for (mi, e) in archive.entries.iter().enumerate() {
            let Some(rest) = e.path.strip_prefix(&norm_prefix) else { continue };
            if let Some((dir, _)) = rest.split_once('/') {
                *subdirs.entry(dir.to_owned()).or_insert(0) += 1;
            } else {
                let head = archive.raw_slice(mi).map(|s| &s[..s.len().min(32)]).unwrap_or(&[]);
                let media = quick_media(&e.file_name, head);
                files.push(Item {
                    name: rest.to_owned(),
                    kind: ItemKind::File,
                    size: e.size,
                    count: None,
                    time: 0,
                    loc: Loc::Engine(Arc::new(BsaMemberLoc {
                        root: self.data.root.clone(),
                        archive_key: archive_key.to_owned(),
                        archive: archive.clone(),
                        index: mi,
                    })),
                    tag: Tag::media(media),
                });
            }
        }

        let mut out: Vec<Item> = subdirs
            .into_iter()
            .map(|(dir, cnt)| {
                let sub = if prefix.is_empty() { dir.clone() } else { format!("{prefix}/{dir}") };
                Item {
                    name: dir,
                    kind: ItemKind::Dir,
                    size: 0,
                    count: Some(cnt),
                    time: 0,
                    loc: Loc::Engine(Arc::new(BsaDirLoc {
                        root: self.data.root.clone(),
                        archive_key: archive_key.to_owned(),
                        archive: archive.clone(),
                        prefix: sub,
                    })),
                    tag: Tag::default(),
                }
            })
            .collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(files);
        out
    }

    fn list_vfs_dir(&self, slot: VfsSlot, prefix: &str) -> Vec<Item> {
        let slot_map = &self.data.slots[slot as usize];
        let mut subdirs: BTreeMap<String, usize> = BTreeMap::new();
        let mut files: Vec<Item> = Vec::new();
        let norm_prefix = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };

        for entry in slot_map.values() {
            let display_rel = vfs_entry_display_path(entry);
            let Some(rest) = display_rel.strip_prefix(&norm_prefix) else { continue };
            if let Some((dir, _)) = rest.split_once('/') {
                *subdirs.entry(dir.to_owned()).or_insert(0) += 1;
            } else {
                let origin = build_vfs_origin_tag(entry);
                let mut tag = Tag::media(entry.media);
                tag.origin = origin;
                files.push(Item {
                    name: rest.to_owned(),
                    kind: ItemKind::File,
                    size: entry.size,
                    count: None,
                    time: 0,
                    loc: Loc::Engine(Arc::new(VfsFileLoc {
                        root: self.data.root.clone(),
                        slot,
                        vfs_key: entry.key.clone(),
                        display_name: display_rel,
                        data: self.data.clone(),
                    })),
                    tag,
                });
            }
        }

        let mut out: Vec<Item> = subdirs
            .into_iter()
            .map(|(dir, cnt)| {
                let sub = if prefix.is_empty() { dir.clone() } else { format!("{prefix}/{dir}") };
                Item {
                    name: dir,
                    kind: ItemKind::Dir,
                    size: 0,
                    count: Some(cnt),
                    time: 0,
                    loc: Loc::Engine(Arc::new(VfsDirLoc { root: self.data.root.clone(), slot, prefix: sub })),
                    tag: Tag::default(),
                }
            })
            .collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(files);
        out
    }

    fn list_disk_dir(&self, dir: &Path, settings: &EngineSettings) -> Result<Vec<Item>> {
        let vp = virtual_paths(settings);
        let is_root = same_path(dir, &self.data.root);
        let mut dirs_out = Vec::new();
        let mut files_out = Vec::new();

        // 虚拟路径根目录下优先放入全部非空 VFS 槽目录
        if vp && is_root {
            for slot in VfsSlot::ALL {
                let cnt = self.data.slots[slot as usize].len();
                if cnt > 0 {
                    dirs_out.push(Item {
                        name: slot.name().to_owned(),
                        kind: ItemKind::Group,
                        size: 0,
                        count: Some(cnt),
                        time: 0,
                        loc: Loc::Engine(Arc::new(VfsDirLoc { root: self.data.root.clone(), slot, prefix: String::new() })),
                        tag: Tag::default(),
                    });
                }
            }
        }

        let rd = std::fs::read_dir(dir).with_context(|| dir.display().to_string())?;
        for entry in rd {
            let entry = entry.with_context(|| dir.display().to_string())?;
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let low = name.to_ascii_lowercase();
            let meta = entry.metadata().ok();
            let time = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);

            if p.is_dir() {
                if vp && is_root && self.data.merged_loose_dirs.contains(&low) {
                    continue;
                }
                let count = std::fs::read_dir(&p).ok().map(|r| r.count());
                dirs_out.push(Item { name, kind: ItemKind::Dir, size: 0, count, time, loc: Loc::Path(p), tag: Tag::default() });
            } else if p.is_file() {
                if vp && is_root && self.data.merged_archives.contains(&low) {
                    continue;
                }
                let fsize = meta.map_or(0, |m| m.len());
                if let Some(&ai) = self.data.archive_by_lower.get(&low)
                    && is_root
                {
                    let arc = &self.data.archives[ai].1;
                    files_out.push(Item {
                        name,
                        kind: ItemKind::Archive,
                        size: fsize,
                        count: Some(arc.entries.len()),
                        time,
                        loc: Loc::Path(p),
                        tag: Tag::default(),
                    });
                    continue;
                }
                let head = read_head_32(&p);
                let media = quick_media(&name, &head);
                files_out.push(Item { name, kind: ItemKind::File, size: fsize, count: None, time, loc: Loc::Path(p), tag: Tag::media(media) });
            }
        }

        dirs_out.sort_by_key(|a| (a.kind != ItemKind::Group, a.name.to_ascii_lowercase()));
        files_out.sort_by_key(|a| a.name.to_ascii_lowercase());
        dirs_out.extend(files_out);
        Ok(dirs_out)
    }

    #[allow(clippy::too_many_arguments)]
    fn load_bytes_content(
        &self, key: String, name: String, file_name: String, bytes: Vec<u8>, mut notes: Vec<String>, override_base_bytes: Option<(String, Vec<u8>)>,
        disk_path: Option<&Path>, task: &Task,
    ) -> Result<Content> {
        task.check()?;
        let low = file_name.to_ascii_lowercase();
        let raw_len = bytes.len() as u64;

        // 1. 视频文件直接交给 FFmpeg 播放器
        if (low.ends_with(".mpg") || low.ends_with(".mpeg") || low.ends_with(".wmv") || low.ends_with(".avi") || low.ends_with(".mp4"))
            && let Some(p) = disk_path
        {
            let (vinfo, body, inspect) = video_body_inspect(MovieSource::File(p.to_path_buf()), raw_len);
            let mut c = Content { key, name, bytes: Arc::new(Vec::new()), info: vinfo, notes, body, edit: None, merged: None, diff: None, inspect: None };
            if let Some(rep) = inspect {
                c = c.with_inspect(rep);
            }
            return Ok(c);
        }

        // 2. BSS-Graphics / BSS-Composition（含 cache/bg_thumb*）
        if bsg::is_bsg_magic(&bytes) {
            match bsg::decode(&bytes)? {
                bsg::DecodedImage::Single(s) => {
                    let h = &s.header;
                    notes.push(prop(tr!("色彩格式", "Color format"), h.color_label()));
                    notes.push(prop(tr!("压缩算法", "Compression"), h.comp_label()));
                    notes.push(prop(tr!("画布偏移", "Canvas offset"), format!("({}, {})", h.pos_x, h.pos_y)));
                    notes.push(prop(tr!("混合与不透明度", "Blend & opacity"), format!("{} / {}", h.blend_label(), h.opacity())));
                    if h.frame_count > 1 {
                        notes.push(prop(tr!("纵向帧数", "Vertical frames"), h.frame_count));
                    }
                    let info = info_line(
                        "BSS-Graphics",
                        "",
                        "",
                        h.comp_label(),
                        Some(raw_len),
                        &[format!("{}×{}", s.frame.width, s.frame.height), h.color_label().to_owned()],
                    );
                    return Ok(Content {
                        key,
                        name,
                        bytes: Arc::new(bytes),
                        info,
                        notes,
                        body: Body::Image(vec![s.frame]),
                        edit: None,
                        merged: None,
                        diff: None,
                        inspect: None,
                    });
                }
                bsg::DecodedImage::Composition(c) => {
                    let layer_cnt = c.layers.len();
                    let (cw, ch) = (c.canvas_width, c.canvas_height);
                    notes.push(prop(tr!("子图层数", "Layer count"), layer_cnt));
                    notes.push(prop(tr!("逻辑画布", "Logical canvas"), format!("{cw}×{ch}")));
                    let info = info_line("BSS-Composition", "", "", "", Some(raw_len), &[format!("{cw}×{ch}"), items(layer_cnt, "图层", "layers")]);
                    let layered = c.into_layered(None)?;
                    return Ok(Content {
                        key,
                        name,
                        bytes: Arc::new(bytes),
                        info,
                        notes,
                        body: Body::Layered(layered),
                        edit: None,
                        merged: None,
                        diff: None,
                        inspect: None,
                    });
                }
            }
        }

        // 3. .link 别名文件
        if bsa::is_link_file(&file_name) {
            let target = encoding::decode(&bytes, Codepage::Cp932).trim().to_owned();
            notes.push(prop(tr!("别名目标", "Alias target"), &target));
            let lines = vec!["#! BISHOP VFS .link alias".to_owned(), format!("target = {target}")];
            let mut merged = None;
            if let Some(vfs_entry) = self.data.lookup(VfsSlot::Graphics, &target)
                && let Ok(tgt_bytes) = self.data.read_origin(&vfs_entry.active)
                && bsg::is_bsg_magic(&tgt_bytes)
                && let Ok(dec) = bsg::decode(&tgt_bytes)
                && let Ok(frame) = dec.to_frame()
            {
                let minfo = info_line("BSS-Graphics (.link)", "", "", "", Some(tgt_bytes.len() as u64), &[format!("{}×{}", frame.width, frame.height)]);
                let mnotes = vec![prop(tr!("解析目标", "Resolved target"), vfs_entry.active.display_source())];
                merged = Some(Box::new(Merged { info: minfo, notes: mnotes, body: Body::Image(vec![frame]) }));
            }
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("VFS .link", "CP932", "", "", Some(raw_len), &[format!("→ {target}")]),
                notes,
                body: Body::text(lines, None),
                edit: None,
                merged,
                diff: None,
                inspect: None,
            });
        }

        // 4. Ogg Vorbis 音频
        if bytes.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(&bytes) {
            let (audio, desc, inspect) = vnab_core::media::decode_audio_inspect(&bytes)?;
            let dur = secs(audio.seconds());
            let ch = audio.channels.len();
            let rate = audio.rate;
            let info = info_line(&desc, "", "", "", Some(raw_len), &[format!("{rate} Hz"), format!("{ch}ch"), dur]);
            let mut c = Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info,
                notes,
                body: Body::Audio(Arc::new(audio)),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            };
            if let Some(rep) = inspect {
                c = c.with_inspect(rep);
            }
            return Ok(c);
        }

        // 5. BSXScript 3.3（bsxx.dat）
        if bsx::probe_head(&bytes).is_some() {
            let script = BsxScript::parse(&bytes)?;
            let code_md5 = script.code_md5();
            let obf_text = if script.obfuscated { "XOR 0xFF" } else { "" };
            notes.push(prop(tr!("字节码 MD5", "Bytecode MD5"), &code_md5));
            notes.push(prop(
                tr!("标签 / 说话人 / 正文", "Labels / Speakers / Messages"),
                format!("{} / {} / {}", script.labels.len(), script.speakers.len(), script.messages.len()),
            ));
            let (disasm_text, rows) = script.format_disasm(Some(4000))?;
            let lines: Vec<String> = disasm_text.lines().map(str::to_owned).collect();
            let info = info_line("BSXScript 3.3", "UTF-16LE", obf_text, "", Some(raw_len), &[items(script.messages.len(), "条文本", "messages")]);
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info,
                notes,
                body: Body::text(lines, Some(Table::new(TableKind::Script, rows))),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 6. bsxx.ini
        if low == "bsxx.ini"
            && let Ok(ini) = BsxxIni::parse(&bytes)
        {
            let text = ini.to_toml_string()?;
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("bsxx.ini", "UTF-16LE", "", "", Some(raw_len), &[]),
                notes,
                body: Body::text(lines, None),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 7. bsxx.cfg
        if low.ends_with(".cfg") {
            let text = encoding::decode(&bytes, Codepage::Cp932);
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            let rows = kv_rows(&lines, ';');
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("bsxx.cfg", "CP932", "", "", Some(raw_len), &[items(lines.len(), "行", "lines")]),
                notes,
                body: Body::text(lines, Some(Table::new(TableKind::Kv, rows))),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 8. cg.dat
        if low == "cg.dat"
            && let Ok(cg) = CgDat::parse(&bytes)
        {
            let text = cg.to_toml_string()?;
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            notes.push(prop(tr!("格式版本", "Version"), format!("v{}", cg.version)));
            notes.push(prop(
                tr!("页 / 组 / 差分 / 键", "Pages / Groups / Vars / Keys"),
                format!("{} / {} / {} / {}", cg.pages.len(), cg.total_groups(), cg.total_variations(), cg.strings.len()),
            ));
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("CCGGallery (cg.dat)", "UTF-16LE", "", "", Some(raw_len), &[items(cg.total_groups(), "组", "groups")]),
                notes,
                body: Body::text(lines, None),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 9. scene.dat
        if low == "scene.dat"
            && let Ok(scenes) = data::parse_scene_dat(&bytes)
        {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            let cols = vec![
                tr!("页", "Page").to_owned(),
                tr!("槽", "Slot").to_owned(),
                tr!("回想标签", "Replay label").to_owned(),
                tr!("缩略图层", "Thumb layers").to_owned(),
                tr!("解锁标记", "Unlock flag").to_owned(),
            ];
            let grid_rows: Vec<(usize, Vec<String>)> = scenes
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    (i + 1, vec![s.page_id.to_string(), s.slot_id.to_string(), s.replay_label.clone(), s.thumb_layers.join(" + "), s.unlock_flag_label.clone()])
                })
                .collect();
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("CThumbnail (scene.dat)", "UTF-8", "", "", Some(raw_len), &[items(scenes.len(), "条回想", "replays")]),
                notes,
                body: Body::text(lines, Some(Table::grid(cols, grid_rows))),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 10. save/no* 与 save/common.dat
        if is_save_slot_name(&low) {
            let slot = SaveSlot::parse(&bytes, self.data.save_thumb_dims())?;
            let md5_status = if self.data.meta.bsxx_code_md5.is_empty() {
                slot.code_md5.clone()
            } else if slot.code_md5.eq_ignore_ascii_case(&self.data.meta.bsxx_code_md5) {
                trf!("{}（与当前脚本 MD5 匹配）", "{} (matches current script MD5)", slot.code_md5)
            } else {
                trf!("{}（与当前脚本 MD5 不一致）", "{} (differs from current script MD5)", slot.code_md5)
            };
            notes.push(prop(tr!("字节码 MD5", "Bytecode MD5"), md5_status));
            notes.push(prop(tr!("存档时间", "Saved at"), format!("{} {}", slot.date, slot.time)));
            notes.push(prop(tr!("天数 / 时段 / 标签号", "Day / Time / Label ID"), format!("{} / {} / {}", slot.day, slot.time_zone, slot.label_id)));
            if !slot.preview_text.is_empty() {
                notes.push(prop(tr!("预览文本", "Preview text"), &slot.preview_text));
            }
            notes.push(prop(tr!("VM 快照", "VM snapshot"), size(slot.vm_state_bytes as u64)));
            if let Some(thumb) = slot.thumbnail {
                return Ok(Content {
                    key,
                    name,
                    bytes: Arc::new(bytes),
                    info: info_line("BISHOP Save", "UTF-16LE", "", "", Some(raw_len), &[format!("{}×{}", thumb.width, thumb.height)]),
                    notes,
                    body: Body::Image(vec![thumb]),
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: None,
                });
            }
            let text = slot.to_toml_string(None, None)?;
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("BISHOP Save", "UTF-16LE", "", "", Some(raw_len), &[]),
                notes,
                body: Body::text(text.lines().map(str::to_owned).collect(), None),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }
        if low == "common.dat"
            && let Ok(cs) = CommonSave::parse(&bytes)
        {
            let expected = (!self.data.meta.bsxx_code_md5.is_empty()).then_some(self.data.meta.bsxx_code_md5.as_str());
            let text = cs.to_toml_string(expected)?;
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("BISHOP common.dat", "", "", "", Some(raw_len), &[]),
                notes,
                body: Body::text(text.lines().map(str::to_owned).collect(), None),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 11. 标准 PNG / BMP
        if (low.ends_with(".png") || low.ends_with(".bmp"))
            && let Ok(frame) = bsg::decode_standard_image(&bytes)
        {
            let fmt = if low.ends_with(".png") { "PNG" } else { "BMP" };
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line(fmt, "", "", "", Some(raw_len), &[format!("{}×{}", frame.width, frame.height)]),
                notes,
                body: Body::Image(vec![frame]),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            });
        }

        // 12. UTF-8 定义表 / 文本文件（define.bsa 成员与 .txt/.db/.layout）
        if is_utf8_text_file(&low) || std::str::from_utf8(&bytes).is_ok() && !bytes.contains(&0) && bytes.len() <= 512 * 1024 {
            let text = String::from_utf8(bytes.clone()).unwrap_or_else(|_| encoding::decode(&bytes, Codepage::Cp932));
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            let diff = override_base_bytes.and_then(|(base_label, old_bytes)| {
                let old_text = String::from_utf8(old_bytes.clone()).unwrap_or_else(|_| encoding::decode(&old_bytes, Codepage::Cp932));
                let old_lines: Vec<String> = old_text.lines().map(str::to_owned).collect();
                let d = diff_lines(&old_lines, &lines, base_label);
                (!d.is_empty()).then(|| Box::new(d))
            });
            return Ok(Content {
                key,
                name,
                bytes: Arc::new(bytes),
                info: info_line("Text", "UTF-8", "", "", Some(raw_len), &[items(lines.len(), "行", "lines")]),
                notes,
                body: Body::text(lines, None),
                edit: None,
                merged: None,
                diff,
                inspect: None,
            });
        }

        // 13. 其余二进制文件
        Ok(Content {
            key,
            name,
            bytes: Arc::new(bytes),
            info: info_line("Binary", "", "", "", Some(raw_len), &[]),
            notes,
            body: Body::Info(vec![trf!("二进制文件（{}）", "Binary file ({})", size(raw_len))]),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        })
    }
}

impl Game for BishopGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::BishopEngine
    }

    fn root(&self) -> &Path {
        &self.data.root
    }

    fn work(&self) -> PathBuf {
        self.data.work.clone()
    }

    fn is_archive(&self, path: &Path) -> bool {
        path.is_file()
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bsa") || e.eq_ignore_ascii_case("mod"))
            && bsa::probe_file(path).ok().flatten().is_some()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            Loc::Path(p) => {
                if p.is_dir() {
                    self.list_disk_dir(p, settings)
                } else if self.is_archive(p) {
                    let key = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                    let arc = if let Some(&ai) = self.data.archive_by_lower.get(&key.to_ascii_lowercase()) {
                        self.data.archives[ai].1.clone()
                    } else {
                        Arc::new(Archive::open(p)?)
                    };
                    Ok(self.list_archive_dir(&key, &arc, ""))
                } else {
                    Ok(Vec::new())
                }
            }
            Loc::Engine(_) => {
                if let Some(dir) = loc.engine::<BsaDirLoc>() {
                    Ok(self.list_archive_dir(&dir.archive_key, &dir.archive, &dir.prefix))
                } else if let Some(vdir) = loc.engine::<VfsDirLoc>() {
                    Ok(self.list_vfs_dir(vdir.slot, &vdir.prefix))
                } else {
                    Ok(Vec::new())
                }
            }
        }
    }

    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        self.children(loc, settings)
    }

    fn load(&self, loc: &Loc, _settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        match loc {
            Loc::Path(p) => {
                let file_name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                let bytes = if file_name.to_ascii_lowercase().ends_with(".mpg") { Vec::new() } else { vnab_core::fsx::read(p)? };
                self.load_bytes_content(loc.key(), loc.name(), file_name, bytes, Vec::new(), None, Some(p), task)
            }
            Loc::Engine(_) => {
                if let Some(m) = loc.engine::<BsaMemberLoc>() {
                    let entry = m.entry().ok_or_else(|| anyhow::anyhow!("{}", tr!("封包成员下标越界", "Archive member index out of bounds")))?;
                    let bytes = m.archive.read_raw(m.index)?;
                    let notes = vec![
                        prop(tr!("封包", "Archive"), &m.archive_key),
                        prop(tr!("路径", "Path"), &entry.path),
                        prop(tr!("偏移", "Offset"), format!("0x{:X}", entry.offset)),
                    ];
                    self.load_bytes_content(loc.key(), loc.name(), entry.file_name.clone(), bytes, notes, None, None, task)
                } else if let Some(vf) = loc.engine::<VfsFileLoc>() {
                    let entry = self.data.lookup(vf.slot, &vf.vfs_key).ok_or_else(|| anyhow::anyhow!("{}", tr!("VFS 条目不存在", "VFS entry not found")))?;
                    let mut notes = vec![
                        prop(tr!("VFS 槽位", "VFS slot"), vf.slot.name()),
                        prop(tr!("逻辑键", "Logical key"), &entry.key),
                        prop(tr!("生效来源", "Active source"), entry.active.display_source()),
                    ];
                    if let Some(ref target) = entry.link_target {
                        notes.push(prop(tr!("别名目标 (.link)", "Alias target (.link)"), target));
                    }
                    if !entry.shadowed.is_empty() {
                        let chain: Vec<String> = entry.shadowed.iter().map(VfsOrigin::display_source).collect();
                        notes.push(prop(tr!("覆盖链", "Override chain"), chain.join(" → ")));
                    }
                    let disk_path = match &entry.active {
                        VfsOrigin::Loose { path, .. } => Some(path.as_path()),
                        VfsOrigin::Archive { .. } => None,
                    };
                    let file_name = entry.active.file_name();
                    let bytes = if file_name.to_ascii_lowercase().ends_with(".mpg") && disk_path.is_some() {
                        Vec::new()
                    } else {
                        self.data.read_origin(&entry.active)?
                    };
                    let base_override = if !entry.shadowed.is_empty() && !entry.update_same_as_base {
                        let base = &entry.shadowed[0];
                        self.data.read_origin(base).ok().map(|b| (base.display_source(), b))
                    } else {
                        None
                    };
                    self.load_bytes_content(loc.key(), loc.name(), file_name, bytes, notes, base_override, disk_path, task)
                } else {
                    bail!("{}", tr!("不支持的预览位置", "Unsupported preview location"))
                }
            }
        }
    }

    fn tools(&self, _settings: &EngineSettings) -> Vec<Tool> {
        let grp_info = tr!("信息", "Info");
        let grp_pak = tr!("封包", "Archives");
        let grp_scr = tr!("脚本与文本", "Script & Text");
        let grp_pic = tr!("图片", "Images");
        let grp_other = tr!("音频 / 存档 / 数据", "Audio / Saves / Data");
        vec![
            Tool::new(words::game_info(), "", vec!["info".into()]).group(grp_info).info(),
            Tool::new(words::unpack_all(), words::into(ARCHIVE_UNPACK), vec!["pak".into(), "extract".into()]).group(grp_pak).produces(Produces::Original),
            Tool::new(words::repack(), words::into_archive_out_dir(), vec!["pak".into(), "pack".into()]).group(grp_pak).write(),
            Tool::new(words::export_all_disasm(), words::into(Text::Scr.txt()), vec!["scr".into(), "export".into()]).group(grp_scr).produces(Produces::Text),
            Tool::new(words::export_all_pairs(), words::into(Text::Msg.txt()), vec!["msg".into(), "export".into()]).group(grp_scr).produces(Produces::Pairs),
            Tool::new(words::import_pairs(), words::into_archive_out_dir(), vec!["msg".into(), "import".into()]).group(grp_scr).write(),
            Tool::new(words::export_all_png(), words::into(PIC_PNG), vec!["pic".into(), "export".into()]).group(grp_pic).produces(Produces::Png),
            Tool::new(words::convert_png(), words::into(PIC_NEW), vec!["pic".into(), "convert".into()]).group(grp_pic).write(),
            Tool::new(words::import_png(), words::into_archive_out_dir(), vec!["pic".into(), "import".into()]).group(grp_pic).write(),
            Tool::new(words::gallery_list(), "", vec!["pic".into(), "gallery".into()]).group(grp_pic).info(),
            Tool::new(tr!("导出全部音频", "Export all audio"), words::into(AUDIO_RAW), vec!["audio".into(), "export".into()])
                .group(grp_other)
                .produces(Produces::Wav),
            Tool::new(words::save_export_all(), words::into(Text::Save.txt()), vec!["save".into(), "export".into()]).group(grp_other).produces(Produces::Text),
            Tool::new(words::export_all_data(), words::into(Text::Data.txt()), vec!["data".into(), "export".into()]).group(grp_other).produces(Produces::Text),
        ]
    }

    fn item_tools(&self, item: &Item, _settings: &EngineSettings) -> Vec<Tool> {
        if item.tag.origin.as_ref().is_some_and(|o| o.missing) {
            return Vec::new();
        }
        match item.kind {
            ItemKind::Archive => {
                let mut out = vec![
                    Tool::new(words::unpack_all(), words::into(ARCHIVE_UNPACK), vec!["pak".into(), "extract".into(), item.name.clone()])
                        .produces(Produces::Original),
                    Tool::new(words::repack(), words::into_archive_out_dir(), vec!["pak".into(), "pack".into(), item.name.clone()]).write(),
                ];
                let low = item.name.to_ascii_lowercase();
                if low.starts_with("graphics") {
                    out.push(
                        Tool::new(words::export_all_png(), words::into(PIC_PNG), vec!["pic".into(), "export".into(), item.name.clone()])
                            .produces(Produces::Png),
                    );
                    out.push(Tool::new(words::convert_png(), words::into(PIC_NEW), vec!["pic".into(), "convert".into(), item.name.clone()]).write());
                    out.push(Tool::new(words::import_png(), words::into_archive_out_dir(), vec!["pic".into(), "import".into(), item.name.clone()]).write());
                } else if low.starts_with("bgm") || low.starts_with("bgs") || low.starts_with("voice") || low.starts_with("se") {
                    out.push(
                        Tool::new(tr!("导出音频", "Export audio"), words::into(AUDIO_RAW), vec!["audio".into(), "export".into(), item.name.clone()])
                            .produces(Produces::Wav),
                    );
                }
                out
            }
            ItemKind::File => {
                let low = item.name.to_ascii_lowercase();
                if low == "bsxx.dat" {
                    return vec![
                        Tool::new(words::export_disasm(), words::into(Text::Scr.txt()), vec!["scr".into(), "export".into()]).produces(Produces::Text),
                        Tool::new(words::export_pairs(), words::into(Text::Msg.txt()), vec!["msg".into(), "export".into()]).produces(Produces::Pairs),
                        Tool::new(words::import_pairs(), words::into_archive_out_dir(), vec!["msg".into(), "import".into()]).write(),
                    ];
                }
                if low == "common.dat" || is_save_slot_name(&low) {
                    return vec![
                        Tool::new(
                            words::save_export(),
                            words::into(Text::Save.txt()),
                            vec!["save".into(), "export".into(), "--only".into(), item.name.clone()],
                        )
                        .produces(Produces::Text),
                    ];
                }
                Vec::new()
            }
            ItemKind::Dir | ItemKind::Group => Vec::new(),
        }
    }

    fn export_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        if item.tag.origin.as_ref().is_some_and(|o| o.missing) || item.kind != ItemKind::File {
            return Vec::new();
        }
        if item.tag.media == Media::Binary {
            return Vec::new();
        }
        let low = item.name.to_ascii_lowercase();
        let mut out = Vec::new();
        match item.tag.media {
            Media::Image => {
                out.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), workplace::png_name(&item.name)).produces(Produces::Png));
                out.push(ExportAction::raw(item.name.clone()));
            }
            Media::Audio => {
                out.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_audio_as(), item.name.clone()).produces(Produces::Wav));
                out.push(ExportAction::raw(item.name.clone()));
            }
            Media::Script => {
                out.push(ExportAction::raw(item.name.clone()));
            }
            Media::Data => {
                if is_save_slot_name(&low) {
                    out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_as(), format!("{}.toml", item.name)).produces(Produces::Text),
                    );
                    out.push(
                        ExportAction::secondary(action_id::EXPORT_THUMBNAIL, words::export_save_thumb(), format!("{}.png", item.name)).produces(Produces::Png),
                    );
                } else {
                    out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_data_as(), format!("{}.toml", item.name)).produces(Produces::Text),
                    );
                }
                out.push(ExportAction::raw(item.name.clone()));
            }
            Media::Text => {
                out.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), item.name.clone()).produces(Produces::Text));
                out.push(ExportAction::raw(item.name.clone()));
            }
            Media::Video | Media::Unknown => {
                out.push(ExportAction::raw(item.name.clone()));
            }
            Media::Binary => {}
        }
        out
    }

    fn export_item(&self, loc: &Loc, id: &str, dest: &Path, _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let bytes = loc.read()?;
        let fname = loc.file_name();
        let low = fname.to_ascii_lowercase();
        let write_out = |data: &[u8]| atomic_write(dest, |tmp| Ok(std::fs::write(tmp, data)?));

        if id == action_id::EXPORT_RAW {
            write_out(&bytes)?;
            return Ok(trf!("已导出原文件到 {}", "Exported original to {}", dest.display()));
        }
        if id == action_id::EXPORT_THUMBNAIL && is_save_slot_name(&low) {
            let slot = SaveSlot::parse(&bytes, self.data.save_thumb_dims())?;
            let thumb = slot.thumbnail.ok_or_else(|| anyhow::anyhow!("{}", tr!("存档不包含缩略图", "Save has no thumbnail")))?;
            let png = bsg::encode_png(&thumb)?;
            write_out(&png)?;
            return Ok(trf!("已导出存档缩略图到 {}", "Exported save thumbnail to {}", dest.display()));
        }
        if id == action_id::EXPORT_EDITABLE {
            if bsg::is_bsg_magic(&bytes) {
                let frame = bsg::decode(&bytes)?.to_frame()?;
                let png = bsg::encode_png(&frame)?;
                write_out(&png)?;
                return Ok(trf!("已导出 PNG 到 {}", "Exported PNG to {}", dest.display()));
            }
            if bsx::probe_head(&bytes).is_some() {
                let script = BsxScript::parse(&bytes)?;
                let pairs = msg::export_bsxx(&script)?;
                write_out(pairs.as_bytes())?;
                return Ok(trf!("已导出双行文本到 {}", "Exported two-line text to {}", dest.display()));
            }
            if low == "bsxx.ini" {
                let toml_text = BsxxIni::parse(&bytes)?.to_toml_string()?;
                write_out(toml_text.as_bytes())?;
                return Ok(trf!("已导出 TOML 到 {}", "Exported TOML to {}", dest.display()));
            }
            if low == "cg.dat" {
                let toml_text = CgDat::parse(&bytes)?.to_toml_string()?;
                write_out(toml_text.as_bytes())?;
                return Ok(trf!("已导出 TOML 到 {}", "Exported TOML to {}", dest.display()));
            }
            if is_save_slot_name(&low) {
                let expected = (!self.data.meta.bsxx_code_md5.is_empty()).then_some(self.data.meta.bsxx_code_md5.as_str());
                let toml_text = SaveSlot::parse(&bytes, self.data.save_thumb_dims())?.to_toml_string(expected, None)?;
                write_out(toml_text.as_bytes())?;
                return Ok(trf!("已导出存档元数据到 {}", "Exported save metadata to {}", dest.display()));
            }
            if low == "common.dat" {
                let expected = (!self.data.meta.bsxx_code_md5.is_empty()).then_some(self.data.meta.bsxx_code_md5.as_str());
                let toml_text = CommonSave::parse(&bytes)?.to_toml_string(expected)?;
                write_out(toml_text.as_bytes())?;
                return Ok(trf!("已导出存档元数据到 {}", "Exported save metadata to {}", dest.display()));
            }
            write_out(&bytes)?;
            return Ok(trf!("已导出到 {}", "Exported to {}", dest.display()));
        }
        bail!("{}", trf!("不支持的导出动作：{id}", "Unsupported export action: {id}"))
    }

    fn import_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        if item.tag.origin.as_ref().is_some_and(|o| o.missing) || item.kind != ItemKind::File {
            return Vec::new();
        }
        if item.tag.media == Media::Binary {
            return Vec::new();
        }
        // 仅对封包内成员提供替换/删除（保护原游戏散文件只读）
        let is_arc_member = item.loc.engine::<BsaMemberLoc>().is_some()
            || item
                .loc
                .engine::<VfsFileLoc>()
                .and_then(|v| self.data.lookup(v.slot, &v.vfs_key))
                .is_some_and(|e| matches!(e.active, VfsOrigin::Archive { .. }));
        if !is_arc_member {
            return Vec::new();
        }
        let mut out = Vec::new();
        if item.tag.media == Media::Image {
            out.push(ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), words::into_archive_out_dir()).extensions(["png", "bmp"]));
        }
        out.push(ImportAction::replace_raw(words::into_archive_out_dir()));
        out.push(ImportAction::delete(words::into_archive_out_dir()));
        out
    }

    fn import_item(&self, loc: &Loc, id: &str, source: Option<&Path>, _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let (archive_key, orig_arc, member_idx) = if let Some(m) = loc.engine::<BsaMemberLoc>() {
            (m.archive_key.clone(), m.archive.clone(), m.index)
        } else if let Some(vf) = loc.engine::<VfsFileLoc>() {
            let entry = self.data.lookup(vf.slot, &vf.vfs_key).ok_or_else(|| anyhow::anyhow!("{}", tr!("找不到 VFS 条目", "VFS entry not found")))?;
            match &entry.active {
                VfsOrigin::Archive { archive_idx, member_idx, archive_key, .. } => {
                    (archive_key.clone(), self.data.archives[*archive_idx].1.clone(), *member_idx)
                }
                VfsOrigin::Loose { .. } => bail!("{}", tr!("散文件不可直接覆盖，请在工作目录操作", "Loose files are read-only; work in workplace")),
            }
        } else {
            bail!("{}", tr!("仅支持对封包内成员执行单项回封", "Item import is only supported for archive members"))
        };

        let out_path = ARCHIVE_OUT.under(&self.data.work).join(&archive_key);
        let base_path = base_archive(&orig_arc.path, &out_path, |p| Ok(bsa::probe_file(p)?.is_some()))?;
        let base = if base_path == orig_arc.path { orig_arc.clone() } else { Arc::new(Archive::open(&base_path)?) };
        let member_path = orig_arc.entries[member_idx].path.clone();
        let base_idx = base
            .find(&member_path)
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("封包中找不到成员：{member_path}", "Member not found in archive: {member_path}")))?;

        match id {
            action_id::DELETE_MEMBER => {
                let mut dels = HashSet::new();
                dels.insert(base_idx);
                bsa::repack(&base, &HashMap::new(), &[], &dels, &out_path)?;
                record_base_stamp(&orig_arc.path, &out_path)?;
                Ok(trf!("已从 {archive_key} 删除 {member_path} 并回封", "Deleted {member_path} from {archive_key} and repacked"))
            }
            action_id::REPLACE_RAW => {
                let src = source.ok_or_else(|| anyhow::anyhow!("{}", tr!("缺少替换源文件路径", "Missing replacement source file path")))?;
                let bytes = vnab_core::fsx::read(src)?;
                let mut reps = HashMap::new();
                reps.insert(base_idx, bytes);
                bsa::repack(&base, &reps, &[], &HashSet::new(), &out_path)?;
                record_base_stamp(&orig_arc.path, &out_path)?;
                Ok(trf!("已替换 {archive_key}\\{member_path} 并回封", "Replaced {archive_key}\\{member_path} and repacked"))
            }
            action_id::REPLACE_IMAGE => {
                let src = source.ok_or_else(|| anyhow::anyhow!("{}", tr!("缺少图片源文件路径", "Missing replacement image file path")))?;
                let img_bytes = vnab_core::fsx::read(src)?;
                let frame = bsg::decode_standard_image(&img_bytes)?;
                let orig_raw = base.raw_slice(base_idx)?;
                let encoded = bsg::reencode_matching_original(orig_raw, &frame)?;
                let mut reps = HashMap::new();
                reps.insert(base_idx, encoded);
                bsa::repack(&base, &reps, &[], &HashSet::new(), &out_path)?;
                record_base_stamp(&orig_arc.path, &out_path)?;
                Ok(trf!("已转换并替换图像 {archive_key}\\{member_path}", "Converted and replaced image {archive_key}\\{member_path}"))
            }
            _ => bail!("{}", trf!("不支持的导入动作：{id}", "Unsupported import action: {id}")),
        }
    }

    fn rebuild(&self, edit: &Edit, text: &str, _settings: &EngineSettings, _task: &Task) -> Result<String> {
        ensure!(edit.saved.starts_with(&self.data.work), "{}", tr!("保存路径必须位于工作目录内", "Save path must be inside workplace"));
        atomic_write(&edit.saved, |tmp| Ok(std::fs::write(tmp, text.as_bytes())?))?;
        Ok(trf!("已保存到 {}", "Saved to {}", edit.saved.display()))
    }

    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        task.check()?;
        let mut guard = self.gallery_cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ref g) = *guard {
            return Ok(Some(g.clone()));
        }
        let built = BishopGallery::build(self.data.clone())?.map(Arc::new);
        *guard = built.clone();
        Ok(built.map(|g| g as Arc<dyn Gallery>))
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, _settings: &EngineSettings, task: &Task) -> Result<String> {
        crate::port::export_port(&self.data, out, options, task)
    }

    fn analyze(&self) -> Vec<(String, String)> {
        crate::cmd::analysis(&self.data)
    }

    fn menu_choices(&self, source: &str, _work: &Path) -> Result<Vec<(String, String)>> {
        if source == "archives" {
            Ok(self
                .data
                .archives
                .iter()
                .map(|(k, a)| (archive_folder_name(k), format!("{k} ({}, {})", a.version.label(), items(a.entries.len(), "成员", "members"))))
                .collect())
        } else {
            Ok(Vec::new())
        }
    }
}

fn vfs_entry_display_path(entry: &VfsEntry) -> String {
    if let Some(ref lo) = entry.link_origin {
        return lo.tree_path();
    }
    entry.active.tree_path()
}

fn build_vfs_origin_tag(entry: &VfsEntry) -> Option<Origin> {
    let link_origin = entry.link_target.as_ref().map(|tgt| Origin {
        label: format!("→ {tgt}"),
        detail: trf!("别名目标：{tgt}（{}）", "Alias target: {tgt} ({})", entry.active.display_source()),
        missing: false,
    });
    if entry.is_overridden() {
        let detail = entry.active.display_source();
        Some(match link_origin {
            Some(prev) => Origin::merge_update(prev, detail, entry.update_same_as_base),
            None => Origin::update(detail, entry.update_same_as_base),
        })
    } else {
        link_origin
    }
}

fn read_head_32(p: &Path) -> Vec<u8> {
    crate::game::read_head_32(p)
}

fn is_utf8_text_file(low: &str) -> bool {
    low.ends_with(".txt")
        || low.ends_with(".db")
        || low.ends_with(".layout")
        || low.ends_with(".xml")
        || low.ends_with(".json")
        || crate::game::is_known_plain_text_name(low)
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use vnab_core::browse::{check_item_menu_bilingual, check_tools};

    #[test]
    fn item_tools_follow_menu_conventions() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_menu_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("save")).unwrap();

        let frame = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![100; 64], delay_ms: 0 };
        let bsg_bytes = bsg::encode_bsg_mode1(&frame, None).unwrap();
        let comp_bytes = bsg::encode_single_layer_composition(&frame, 8, 8, 1, 1).unwrap();
        let arc_g = tmp.join("Graphics.bsa");
        bsa::pack(&arc_g, bsa::Version::V3, &[("bg/bg01.bsg", bsg_bytes.as_slice()), ("ev/ev01.bsg", comp_bytes.as_slice())]).unwrap();
        let arc_b = tmp.join("bgm.bsa");
        bsa::pack(&arc_b, bsa::Version::V3, &[("bgm01.ogg", b"OggS\0\0\0\0\0\0\0\0")]).unwrap();
        let arc_d = tmp.join("define.bsa");
        bsa::pack(&arc_d, bsa::Version::V3, &[("scene_name.db", b"{\"L00\": \"A\"}")]).unwrap();
        std::fs::write(tmp.join("bsxx.dat"), bsx::build_synthetic_script(&["L00"], &["芳乃"], &["「テスト」"])).unwrap();
        std::fs::write(tmp.join("cg.dat"), CgDat::synthetic_v2(&["bg01"])).unwrap();
        std::fs::write(tmp.join("bsxx.cfg"), b"[main window]\nwidth = 1024\nheight = 768\n").unwrap();
        std::fs::write(tmp.join("game.exe"), b"MZ\x90\0").unwrap();

        let game = BishopGame::open(&tmp).unwrap();
        let settings = EngineSettings::default();

        // 校验全部游戏级工具菜单分组
        let mut by_group: BTreeMap<String, Vec<Tool>> = BTreeMap::new();
        for t in game.tools(&settings) {
            by_group.entry(t.group.clone()).or_default().push(t);
        }
        for (grp, list) in &by_group {
            check_tools(grp, list).unwrap();
        }

        // 校验各类条目的中英双语菜单契约
        let g_arc = Arc::new(Archive::open(&arc_g).unwrap());
        let b_arc = Arc::new(Archive::open(&arc_b).unwrap());
        let d_arc = Arc::new(Archive::open(&arc_d).unwrap());

        let sample_items = vec![
            Item { name: "Graphics.bsa".into(), kind: ItemKind::Archive, size: 100, count: Some(2), time: 0, loc: Loc::Path(arc_g), tag: Tag::default() },
            Item { name: "bgm.bsa".into(), kind: ItemKind::Archive, size: 100, count: Some(1), time: 0, loc: Loc::Path(arc_b), tag: Tag::default() },
            Item {
                name: "bg01.bsg".into(),
                kind: ItemKind::File,
                size: 64,
                count: None,
                time: 0,
                loc: Loc::Engine(Arc::new(BsaMemberLoc { root: tmp.clone(), archive_key: "Graphics.bsa".into(), archive: g_arc.clone(), index: 0 })),
                tag: Tag::media(Media::Image),
            },
            Item {
                name: "bgm01.ogg".into(),
                kind: ItemKind::File,
                size: 64,
                count: None,
                time: 0,
                loc: Loc::Engine(Arc::new(BsaMemberLoc { root: tmp.clone(), archive_key: "bgm.bsa".into(), archive: b_arc, index: 0 })),
                tag: Tag::media(Media::Audio),
            },
            Item {
                name: "scene_name.db".into(),
                kind: ItemKind::File,
                size: 32,
                count: None,
                time: 0,
                loc: Loc::Engine(Arc::new(BsaMemberLoc { root: tmp.clone(), archive_key: "define.bsa".into(), archive: d_arc, index: 0 })),
                tag: Tag::media(Media::Text),
            },
            Item {
                name: "bsxx.dat".into(),
                kind: ItemKind::File,
                size: 512,
                count: None,
                time: 0,
                loc: Loc::Path(tmp.join("bsxx.dat")),
                tag: Tag::media(Media::Script),
            },
            Item {
                name: "cg.dat".into(),
                kind: ItemKind::File,
                size: 64,
                count: None,
                time: 0,
                loc: Loc::Path(tmp.join("cg.dat")),
                tag: Tag::media(Media::Data),
            },
            Item {
                name: "no001".into(),
                kind: ItemKind::File,
                size: 512,
                count: None,
                time: 0,
                loc: Loc::Path(tmp.join("save").join("no001")),
                tag: Tag::media(Media::Data),
            },
            Item {
                name: "game.exe".into(),
                kind: ItemKind::File,
                size: 64,
                count: None,
                time: 0,
                loc: Loc::Path(tmp.join("game.exe")),
                tag: Tag::media(Media::Binary),
            },
            Item {
                name: "missing.bsg".into(),
                kind: ItemKind::File,
                size: 0,
                count: None,
                time: 0,
                loc: Loc::Path(tmp.join("missing.bsg")),
                tag: Tag { media: Media::Image, origin: Some(Origin { label: "missing".into(), detail: "test".into(), missing: true }), ..Tag::default() },
            },
        ];

        for item in &sample_items {
            check_item_menu_bilingual(item, || (game.item_tools(item, &settings), game.export_actions(item, &settings), game.import_actions(item, &settings)))
                .unwrap_or_else(|e| panic!("menu check failed for {}: {e}", item.name));
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn virtual_paths_deduplicates_archives_and_exposes_override_tags() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_vp_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("bgm")).unwrap();

        bsa::pack(&tmp.join("bgm.bsa"), bsa::Version::V3, &[("bgm01.ogg", b"OggS_BASE"), ("bgm02.ogg", b"OggS_SAME")]).unwrap();
        std::fs::write(tmp.join("bgm").join("bgm01.ogg"), b"OggS_LOOSE_DIFF").unwrap();
        std::fs::write(tmp.join("bgm").join("bgm02.ogg"), b"OggS_SAME").unwrap();
        std::fs::write(tmp.join("bsxx.dat"), bsx::build_synthetic_script(&["L00"], &[], &["hi"])).unwrap();

        let game = BishopGame::open(&tmp).unwrap();
        let mut vp = EngineSettings::default();
        vp.insert(vnab_core::browse::VIRTUAL_PATHS.to_owned(), toml::Value::Boolean(true));

        let vroot = game.children(&Loc::Path(tmp.clone()), &vp).unwrap();
        let names: BTreeSet<&str> = vroot.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains("bgm"));
        assert!(names.contains("bsxx.dat"));
        assert!(!names.contains("bgm.bsa"));

        let bgm_slot = vroot.iter().find(|i| i.name == "bgm" && i.kind == ItemKind::Group).unwrap();
        let bgm_items = game.children(&bgm_slot.loc, &vp).unwrap();
        let b1 = bgm_items.iter().find(|i| i.name == "bgm01.ogg").unwrap();
        let b2 = bgm_items.iter().find(|i| i.name == "bgm02.ogg").unwrap();
        assert_eq!(b1.tag.origin.as_ref().map(|o| o.label.as_str()), Some("update"));
        assert!(b2.tag.origin.as_ref().is_some_and(Origin::is_update_same));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn overview_analysis_and_open_task_match_protocol() {
        struct CaptureSink(Arc<Mutex<Vec<vnab_core::log::Record>>>);
        impl vnab_core::task::Sink for CaptureSink {
            fn record(&self, r: &vnab_core::log::Record) {
                self.0.lock().unwrap_or_else(PoisonError::into_inner).push(r.clone());
            }
        }

        let tmp = std::env::temp_dir().join(format!("vnab_bishop_overview_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("save")).unwrap();

        let f1 = vnab_core::browse::Frame { width: 2, height: 2, channels: 4, pixels: vec![30; 16], delay_ms: 0 };
        let f2 = vnab_core::browse::Frame { width: 2, height: 2, channels: 4, pixels: vec![210; 16], delay_ms: 0 };
        let b1 = bsg::encode_bsg_mode1(&f1, None).unwrap();
        let b2 = bsg::encode_bsg_mode1(&f2, None).unwrap();
        bsa::pack(&tmp.join("Graphics.bsa"), bsa::Version::V3, &[("bg/bg01.bsg", b1.as_slice()), ("ev/alias01.link", b"bg01\r\n")]).unwrap();
        bsa::pack(&tmp.join("Graphics_chs.mod"), bsa::Version::V3, &[("bg/bg01.bsg", b2.as_slice())]).unwrap();
        bsa::pack(&tmp.join("define.bsa"), bsa::Version::V3, &[("scene_name.db", b"{\"L00\":\"scene\"}")]).unwrap();
        std::fs::write(tmp.join("bsxx.dat"), bsx::build_synthetic_script(&["L00"], &["芳乃"], &["「おはよう」"])).unwrap();
        let ini = BsxxIni {
            mutex_name: "TEST@BISHOP".into(),
            window_title: "テスト作品".into(),
            hero_surname: "大和".into(),
            hero_given_name: "花咲夜".into(),
            flags: [1, 3, 1, 0],
            timeout_ms: 2000,
            feature_mask: 0,
        };
        std::fs::write(tmp.join("bsxx.ini"), ini.encode()).unwrap();
        std::fs::write(tmp.join("bsxx.cfg"), b"[main window]\nwidth = 1024\nheight = 768\n").unwrap();
        std::fs::write(tmp.join("cg.dat"), CgDat::synthetic_v2(&["bg01"])).unwrap();
        std::fs::write(tmp.join("scene.dat"), "0,0,L00,,bg01,label_00\n").unwrap();
        std::fs::write(tmp.join("save").join("no001"), b"dummy").unwrap();

        vnab_core::i18n::with_zh(true, || {
            let captured = Arc::new(Mutex::new(Vec::new()));
            let task = Task::new(CaptureSink(captured.clone()));
            let game = BishopGame::open_task(&tmp, &task).unwrap();

            // GUI 打开时仅输出一条规范的 读取 汇总行（含用时与 update 数）。
            let recs = captured.lock().unwrap_or_else(PoisonError::into_inner);
            let read_lines: Vec<&Line> = recs
                .iter()
                .filter_map(|r| match r {
                    vnab_core::log::Record::Line(l) if l.cat == Cat::Read.name() => Some(l),
                    _ => None,
                })
                .collect();
            assert_eq!(read_lines.len(), 1, "{read_lines:?}");
            assert_eq!(read_lines[0].level, vnab_core::task::Level::Ok);
            assert!(
                read_lines[0].text.contains("3 封包") && read_lines[0].text.contains("4 成员") && read_lines[0].text.contains("1 update"),
                "{}",
                read_lines[0].text
            );
            assert!(!read_lines[0].value.is_empty());

            let (meta, grp) = vnab_core::log::overview::parse("BISHOP", game.analyze());
            assert_eq!(meta.badge.as_deref(), Some("BISHOP · BSX 3.3"));
            assert_eq!(meta.title.as_deref(), Some("BISHOP · BSX 3.3"));
            assert_eq!(meta.summary.as_deref(), Some("BSArc v3 · 3 封包 · 1 update"));
            assert!(!meta.warn);
            let tip = meta.tip.as_deref().unwrap();
            assert!(
                tip.contains("BISHOP · BSX 3.3") && tip.contains("テスト作品") && tip.contains("1024×768") && tip.contains("封包：3 封包 · 4 成员"),
                "{tip}"
            );

            let pairs = match &grp.body[0] {
                vnab_core::log::Record::Pairs(p) => p,
                other => panic!("expected Pairs, got {other:?}"),
            };
            assert!(pairs.rows.iter().all(|r| r.key != "概览" && r.key != "Overview"), "{pairs:?}");
            let keys: Vec<&str> = pairs.rows.iter().map(|r| r.key.as_str()).collect();
            assert_eq!(keys, ["标题", "画面", "人名", "脚本", "鉴赏", "VFS"]);
            let short_md5 = vnab_core::log::hash(&game.data.meta.bsxx_code_md5);
            let scr_pair = pairs.rows.iter().find(|r| r.key == "脚本").unwrap();
            assert!(scr_pair.value.contains(&short_md5) && scr_pair.value.contains("明文"), "{}", scr_pair.value);
            let vfs_pair = pairs.rows.iter().find(|r| r.key == "VFS").unwrap();
            assert!(vfs_pair.value.contains(".link"), "{}", vfs_pair.value);

            let table = match &grp.body[1] {
                vnab_core::log::Record::Table(t) => t,
                other => panic!("expected Table, got {other:?}"),
            };
            assert_eq!(table.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["封包", "成员", "update", "大小", "压缩"]);
            assert_eq!(table.rows.len(), 3);
            let gfx_row = table.rows.iter().find(|r| r[0] == "Graphics.bsa").unwrap();
            assert_eq!(gfx_row[2], "1");
            assert_eq!(gfx_row[4], "PackBits RLE");
            let def_row = table.rows.iter().find(|r| r[0] == "define.bsa").unwrap();
            assert_eq!(def_row[2], "0");
            assert_eq!(def_row[4], "无");
        });

        // 英文界面 + 无 bsxx.dat / 无 update 降级分支校验
        vnab_core::i18n::with_zh(false, || {
            let game = BishopGame::open(&tmp).unwrap();
            let (meta, grp) = vnab_core::log::overview::parse("BISHOP", game.analyze());
            assert_eq!(meta.summary.as_deref(), Some("BSArc v3 · 3 archives · 1 update"));
            let pairs = match &grp.body[0] {
                vnab_core::log::Record::Pairs(p) => p,
                other => panic!("expected Pairs, got {other:?}"),
            };
            let vfs_pair = pairs.rows.iter().find(|r| r.key == "VFS").unwrap();
            assert!(vfs_pair.value.contains("1 .link alias"), "{}", vfs_pair.value);
        });

        let tmp_plain = std::env::temp_dir().join(format!("vnab_bishop_overview_plain_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_plain);
        std::fs::create_dir_all(&tmp_plain).unwrap();
        bsa::pack(&tmp_plain.join("define.bsa"), bsa::Version::V3, &[("a.txt", b"ok")]).unwrap();
        vnab_core::i18n::with_zh(true, || {
            let plain = BishopGame::open(&tmp_plain).unwrap();
            let (meta, grp) = vnab_core::log::overview::parse("BISHOP", plain.analyze());
            assert_eq!(meta.badge.as_deref(), Some("BISHOP · BSArc v3"));
            assert_eq!(meta.title.as_deref(), Some("BISHOP"));
            assert_eq!(meta.summary.as_deref(), Some("BSArc v3 · 1 封包"));
            let table = grp
                .body
                .iter()
                .find_map(|r| match r {
                    vnab_core::log::Record::Table(t) => Some(t),
                    _ => None,
                })
                .unwrap();
            assert_eq!(table.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["封包", "成员", "大小", "压缩"]);
        });

        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_dir_all(&tmp_plain);
    }
}
