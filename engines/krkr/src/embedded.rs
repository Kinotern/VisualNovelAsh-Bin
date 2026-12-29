//! 编进 KiriKiri exe 本体的内嵌文件：
//! - `bres://./` PE 资源（Hxv4 解密后的 `RCDATA/STARTUP.TJS` 与解压后的 `RCDATA/BOOTSTRAP`、`RCDATA/PLUGIN` 及其他自定义 `RCDATA`）；
//! - PE `TEXT` 资源（`TEXT/127` 启动路径、`TEXT/139` 内嵌 `.cf` 配置、`TEXT/141` `optiondesc.json`、`TEXT/142` `license.txt`）；
//! - KrKr2 尾部内嵌配置区（`XOPT_EMBED_AREA_`）；
//! - 经典 Cxdec 编进 exe 的 zlib 压缩内置模块（DLL）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::encoding::Codepage;

use crate::io::{u32_at, utf16};
use crate::pe::{Id, Image, ResName};

/// 从 exe 尾部最多读取这么多字节用于识别 `XOPT_EMBED_AREA_`（避免读入数 GB 自包含 XP3）。
const OVERLAY_PROBE: usize = 64 << 10;

/// PE 资源文本写回时的字节编码形态。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PeWireEncoding {
    Utf8 { nul_terminated: bool },
    Utf16Le { bom: bool, nul_terminated: bool },
    RawText { nul_terminated: bool },
}

/// 内嵌文件的写回目标：修改后永远只写进 `<workplace>/archive/out/<rel_exe>`，绝不改游戏原文件。
#[derive(Debug, Clone)]
pub enum PatchTarget {
    /// 可通过 Win32 PE 资源更新写回的文本 / JSON / 脚本资源。
    PeResource { kind: ResName, name: ResName, lang: u16, encoding: PeWireEncoding },
    /// Hxv4 加密的 `RCDATA/STARTUP.TJS`（TJS2 源码 / 反汇编重新编译后按原 `startup_dir` 与 `salt` 加密写回）。
    Hxv4Startup { lang: u16, startup_dir: String, salt: Vec<u8> },
    /// KrKr2 尾部附加区 `XOPT_EMBED_AREA_`。
    Krkr2Xopt,
    /// 只读载荷（二进制 DLL、未知加密块，或外层为不可直接改写的拼接壳）。
    ReadOnly,
}

/// 一个编译/内嵌在 exe 里的真实文件。
#[derive(Debug, Clone)]
pub struct EmbeddedFile {
    pub exe: PathBuf,
    pub exe_name: String,
    pub name: String,
    /// 来源简述（属性区“内嵌位置”的值）。
    pub source: String,
    /// 完整依据（悬停说明）。
    pub detail: String,
    pub bytes: Arc<Vec<u8>>,
    /// 已知确切编码时指定（如 UTF-8 JSON / UTF-8 许可证），避免按游戏 CP932 误解。
    pub read_encoding: Option<Codepage>,
    /// 写回目标（`ReadOnly` 表示不可直接在编辑器里修改回写）。
    pub patch: PatchTarget,
    /// 修改写回方式 / 只读原因说明（供属性区与提示展示）。
    pub patch_note: Option<String>,
}

impl EmbeddedFile {
    #[must_use]
    pub fn is_editable(&self) -> bool {
        !matches!(self.patch, PatchTarget::ReadOnly)
    }
}

/// 单个引擎 exe 下的内嵌文件组（在虚拟路径根下列为 `<exe名>>` 独立组）。
#[derive(Debug, Clone)]
pub struct EmbeddedGroup {
    pub exe: PathBuf,
    pub exe_name: String,
    pub storage: String,
    pub files: Vec<EmbeddedFile>,
}

fn trim_trailing_nul(b: &[u8]) -> &[u8] {
    let end = b.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
    &b[..end]
}

/// 尝试将纯 UTF-16LE（带或不带 BOM）资源解成可读文本；要求全为有效 UTF-16 且无乱码控制字符。
fn decode_utf16le_text(b: &[u8]) -> Option<String> {
    let body = b.strip_prefix(&[0xFF, 0xFE]).unwrap_or(b);
    if body.is_empty() || !body.len().is_multiple_of(2) {
        return None;
    }
    let s = utf16(body).ok()?;
    let trimmed = s.trim_end_matches('\0');
    if trimmed.is_empty() {
        return None;
    }
    let bad = trimmed.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'));
    (!bad).then(|| trimmed.to_owned())
}

fn decode_plain_utf8(b: &[u8]) -> Option<&str> {
    let t = trim_trailing_nul(b);
    if t.is_empty() {
        return None;
    }
    let s = std::str::from_utf8(t).ok()?;
    let bad = s.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'));
    (!bad).then_some(s)
}

/// 解析 KrKr2 尾部 `XOPT_EMBED_AREA_`：16 字节魔数 + u32 负载长度 + NUL 分隔的选项文本与受保护选项表。
fn parse_krkr2_xopt(overlay: &[u8]) -> Option<Vec<u8>> {
    const MAGIC: &[u8] = b"XOPT_EMBED_AREA_";
    let at = crate::pe::find(overlay, MAGIC)?;
    let size = u32_at(overlay, at + MAGIC.len())? as usize;
    let payload = overlay.get(at + MAGIC.len() + 4..at + MAGIC.len() + 4 + size)?;
    let mut parts: Vec<&str> = Vec::new();
    let mut first_opts: Option<&str> = None;
    let mut pos = 0usize;
    let mut seg_idx = 0usize;
    while pos < payload.len() {
        let end = payload[pos..].iter().position(|&b| b == 0).map_or(payload.len(), |r| pos + r);
        let slice = &payload[pos..end];
        if seg_idx == 0 {
            if let Ok(s) = std::str::from_utf8(slice)
                && !s.trim().is_empty()
            {
                first_opts = Some(s.trim_end());
            }
        } else if !slice.is_empty()
            && let Ok(s) = std::str::from_utf8(slice)
        {
            parts.push(s);
        }
        seg_idx += 1;
        pos = end + 1;
        if payload.get(pos..).is_some_and(|rest| rest.iter().all(|&b| b == 0)) {
            break;
        }
    }
    let mut out = String::new();
    if let Some(opts) = first_opts {
        out.push_str(opts);
        out.push('\n');
    }
    for (idx, p) in parts.iter().enumerate() {
        if !out.is_empty() {
            out.push('\n');
        }
        let head = if idx == 0 {
            tr!("; 受保护选项列表（XOPT_EMBED_AREA_）", "; protected options (XOPT_EMBED_AREA_)")
        } else {
            tr!("; 附加选项段（XOPT_EMBED_AREA_）", "; extra options (XOPT_EMBED_AREA_)")
        };
        out.push_str(head);
        out.push('\n');
        out.push_str(p);
        out.push('\n');
    }
    if out.is_empty() {
        return None;
    }
    Some(out.into_bytes())
}

fn is_vcl_form(name: &ResName, data: &[u8]) -> bool {
    matches!(name, ResName::Name(s) if s.eq_ignore_ascii_case("DVCLAL")) || data.starts_with(b"TPF0")
}

/// 若资源载荷落在未脱壳的 UPX 压缩段内，磁盘上是压缩流而不是原始资源，跳过以免列出乱码。
fn in_packed_section(img: &Image<'_>, data: &[u8]) -> bool {
    let base = img.bytes.as_ptr() as usize;
    let ptr = data.as_ptr() as usize;
    let Some(off) = ptr.checked_sub(base) else { return false };
    img.sections.iter().any(|s| {
        (s.name.eq_ignore_ascii_case("UPX0")
            || s.name.eq_ignore_ascii_case("UPX1")
            || s.name.eq_ignore_ascii_case(".upx0")
            || s.name.eq_ignore_ascii_case(".upx1"))
            && s.raw.contains(&off)
    })
}

/// 从已读出的单个 PE 本体与附加数据中提取全部内嵌文件。
/// 当 `origin` 为静态脱壳外壳或同级 `.crack.exe` 时，保留可回写目标并在写回时以脱壳版 PE 为基底；
/// SoftDenchi 拼接壳维持只读。
#[cfg(test)]
pub(crate) fn extract_from_pe(exe: &Path, pe_bytes: &[u8], overlay: &[u8]) -> Vec<EmbeddedFile> {
    extract_from_pe_opts(exe, pe_bytes, overlay, &crate::pe::PeOrigin::Direct)
}

pub(crate) fn extract_from_pe_opts(exe: &Path, pe_bytes: &[u8], overlay: &[u8], origin: &crate::pe::PeOrigin) -> Vec<EmbeddedFile> {
    let Some(img) = Image::parse(pe_bytes) else { return Vec::new() };
    let exe_name = crate::game::file_name(exe);
    let can_edit_origin = origin.is_editable();
    let write_note = origin.write_back_note();
    let mut files: Vec<EmbeddedFile> = Vec::new();
    let mut push = |name: String, source: String, detail: String, bytes: Vec<u8>, read_encoding: Option<Codepage>, patch: PatchTarget| {
        let (patch, patch_note) = if matches!(patch, PatchTarget::ReadOnly) {
            (PatchTarget::ReadOnly, None)
        } else if !can_edit_origin {
            (PatchTarget::ReadOnly, write_note.clone())
        } else {
            (patch, write_note.clone())
        };
        files.push(EmbeddedFile {
            exe: exe.to_path_buf(),
            exe_name: exe_name.clone(),
            name,
            source,
            detail,
            bytes: Arc::new(bytes),
            read_encoding,
            patch,
            patch_note,
        });
    };

    // 1. Hxv4 / bres://./ 加密资源（STARTUP.TJS 字节码与 BOOTSTRAP 内置 DLL）。
    let mut handled_startup = false;
    let mut handled_bootstrap = false;
    if let Some(bres) = crate::keys::startup::decrypt_bres(&img) {
        handled_startup = true;
        push(
            "startup.tjs".to_owned(),
            tr!("PE 资源 RCDATA/STARTUP.TJS（Hxv4 解密）", "PE resource RCDATA/STARTUP.TJS (Hxv4 decrypted)").to_owned(),
            format!("bres://./{}/startup.tjs", bres.startup_dir),
            bres.startup_tjs,
            None,
            PatchTarget::Hxv4Startup { lang: bres.startup_lang, startup_dir: bres.startup_dir, salt: bres.salt },
        );
        if let Some(dll) = bres.bootstrap_dll {
            handled_bootstrap = true;
            let detail = bres.bootstrap_dir.map_or_else(|| "RCDATA/BOOTSTRAP".to_owned(), |d| format!("bres://./{d}/bootstrap"));
            push(
                "bootstrap.dll".to_owned(),
                tr!("PE 资源 RCDATA/BOOTSTRAP（Hxv4 解密 + zlib 解压）", "PE resource RCDATA/BOOTSTRAP (Hxv4 decrypted + zlib inflated)").to_owned(),
                detail,
                dll,
                None,
                PatchTarget::ReadOnly,
            );
        }
    }

    // 2. 其余 RCDATA 资源（排除 Delphi/BCB 窗体资源 TPF0 / DVCLAL 及未脱壳 UPX 段内资源）。
    for (res_name, lang, data) in img.resources_of_with_lang(Id::Number(10)) {
        if data.is_empty() || is_vcl_form(&res_name, data) || in_packed_section(&img, data) {
            continue;
        }
        if handled_startup && matches!(&res_name, ResName::Name(s) if s.eq_ignore_ascii_case("STARTUP.TJS")) {
            continue;
        }
        if handled_bootstrap && matches!(&res_name, ResName::Name(s) if s.eq_ignore_ascii_case("BOOTSTRAP")) {
            continue;
        }
        let source = trf!("PE 资源 RCDATA/{res_name}", "PE resource RCDATA/{res_name}");
        let detail = format!("bres://./{res_name}");
        let rcdata_patch = |enc: PeWireEncoding| PatchTarget::PeResource { kind: ResName::Number(10), name: res_name.clone(), lang, encoding: enc };
        let nul_terminated = data.last() == Some(&0);
        match &res_name {
            ResName::Name(s) if s.eq_ignore_ascii_case("PLUGIN") => {
                if data.starts_with(&[0xFF, 0xFE]) {
                    let nul = data.len() >= 2 && data.ends_with(&[0, 0]);
                    push(
                        "plugin.txt".to_owned(),
                        source,
                        detail,
                        data.to_vec(),
                        None,
                        rcdata_patch(PeWireEncoding::Utf16Le { bom: true, nul_terminated: nul }),
                    );
                } else if decode_plain_utf8(data).is_some() {
                    push("plugin.txt".to_owned(), source, detail, data.to_vec(), None, rcdata_patch(PeWireEncoding::Utf8 { nul_terminated }));
                } else {
                    push("plugin.bin".to_owned(), source, detail, data.to_vec(), None, PatchTarget::ReadOnly);
                }
            }
            ResName::Name(s) => {
                let low = s.to_ascii_lowercase();
                let (fname, patch) = if data.starts_with(&[0xFF, 0xFE]) {
                    let nul = data.len() >= 2 && data.ends_with(&[0, 0]);
                    let n = if low.contains('.') { low } else { format!("{low}.txt") };
                    (n, rcdata_patch(PeWireEncoding::Utf16Le { bom: true, nul_terminated: nul }))
                } else if decode_plain_utf8(data).is_some() {
                    let n = if low.contains('.') { low } else { format!("{low}.txt") };
                    (n, rcdata_patch(PeWireEncoding::Utf8 { nul_terminated }))
                } else if low.contains('.') {
                    (low, PatchTarget::ReadOnly)
                } else {
                    (format!("{low}.bin"), PatchTarget::ReadOnly)
                };
                push(fname, source, detail, data.to_vec(), None, patch);
            }
            ResName::Number(n) => {
                push(format!("rcdata_{n}.bin"), source, detail, data.to_vec(), None, PatchTarget::ReadOnly);
            }
        }
    }

    // 3. PE TEXT 资源（KrKrZ 内嵌启动路径、.cf 配置、选项描述 JSON、许可证等）。
    for (res_name, lang, data) in img.resources_of_with_lang(Id::Name("TEXT")) {
        if data.is_empty() || in_packed_section(&img, data) {
            continue;
        }
        let text_patch = |enc: PeWireEncoding| PatchTarget::PeResource { kind: ResName::Name("TEXT".to_owned()), name: res_name.clone(), lang, encoding: enc };
        let nul8 = data.last() == Some(&0);
        let nul16 = data.len() >= 2 && data.ends_with(&[0, 0]);
        let has_bom16 = data.starts_with(&[0xFF, 0xFE]);
        match &res_name {
            ResName::Number(127) => {
                if let Some(text) = decode_utf16le_text(data) {
                    push(
                        "startup_path.txt".to_owned(),
                        tr!("PE 资源 TEXT/127（内嵌启动路径）", "PE resource TEXT/127 (embedded startup path)").to_owned(),
                        text.clone(),
                        text.into_bytes(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf16Le { bom: has_bom16, nul_terminated: nul16 }),
                    );
                } else if let Some(text) = decode_plain_utf8(data) {
                    push(
                        "startup_path.txt".to_owned(),
                        tr!("PE 资源 TEXT/127（内嵌启动路径）", "PE resource TEXT/127 (embedded startup path)").to_owned(),
                        text.to_owned(),
                        text.as_bytes().to_vec(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf8 { nul_terminated: nul8 }),
                    );
                } else {
                    push(
                        "text_127.bin".to_owned(),
                        tr!("PE 资源 TEXT/127", "PE resource TEXT/127").to_owned(),
                        format!("{exe_name} TEXT/127"),
                        data.to_vec(),
                        None,
                        PatchTarget::ReadOnly,
                    );
                }
            }
            ResName::Number(139) => {
                let clean = trim_trailing_nul(data);
                let enc = std::str::from_utf8(clean).ok().map(|_| Codepage::Utf8);
                let wire = if enc.is_some() { PeWireEncoding::Utf8 { nul_terminated: nul8 } } else { PeWireEncoding::RawText { nul_terminated: nul8 } };
                push(
                    "embedded.cf".to_owned(),
                    tr!("PE 资源 TEXT/139（内嵌引擎配置）", "PE resource TEXT/139 (embedded engine config)").to_owned(),
                    tr!("吉里吉里 Z 编译进 exe 的默认引擎选项（.cf）", "Default engine options (.cf) compiled into the KiriKiri Z exe").to_owned(),
                    clean.to_vec(),
                    enc,
                    text_patch(wire),
                );
            }
            ResName::Number(141) => {
                let clean = trim_trailing_nul(data);
                let is_json = std::str::from_utf8(clean).is_ok_and(|s| matches!(s.trim_start().as_bytes().first(), Some(b'[' | b'{')));
                if is_json {
                    push(
                        "optiondesc.json".to_owned(),
                        tr!("PE 资源 TEXT/141（选项说明 JSON）", "PE resource TEXT/141 (option descriptions JSON)").to_owned(),
                        "IDR_OPTION_DESC_JSON".to_owned(),
                        clean.to_vec(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf8 { nul_terminated: nul8 }),
                    );
                } else {
                    push(
                        "text_141.bin".to_owned(),
                        tr!("PE 资源 TEXT/141（非明文或已加密）", "PE resource TEXT/141 (non-plain or encrypted)").to_owned(),
                        "IDR_OPTION_DESC_JSON".to_owned(),
                        data.to_vec(),
                        None,
                        PatchTarget::ReadOnly,
                    );
                }
            }
            ResName::Name(s) if s.eq_ignore_ascii_case("IDR_OPTION_DESC_JSON") => {
                let clean = trim_trailing_nul(data);
                let is_json = std::str::from_utf8(clean).is_ok_and(|t| matches!(t.trim_start().as_bytes().first(), Some(b'[' | b'{')));
                if is_json {
                    push(
                        "optiondesc.json".to_owned(),
                        tr!(
                            "PE 资源 TEXT/IDR_OPTION_DESC_JSON（插件选项说明 JSON）",
                            "PE resource TEXT/IDR_OPTION_DESC_JSON (plugin option descriptions JSON)"
                        )
                        .to_owned(),
                        "IDR_OPTION_DESC_JSON".to_owned(),
                        clean.to_vec(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf8 { nul_terminated: nul8 }),
                    );
                } else if let Some(t) = decode_utf16le_text(data) {
                    push(
                        "optiondesc.json".to_owned(),
                        tr!(
                            "PE 资源 TEXT/IDR_OPTION_DESC_JSON（插件选项说明 JSON）",
                            "PE resource TEXT/IDR_OPTION_DESC_JSON (plugin option descriptions JSON)"
                        )
                        .to_owned(),
                        "IDR_OPTION_DESC_JSON".to_owned(),
                        t.into_bytes(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf16Le { bom: has_bom16, nul_terminated: nul16 }),
                    );
                } else {
                    push(
                        "optiondesc.bin".to_owned(),
                        tr!("PE 资源 TEXT/IDR_OPTION_DESC_JSON", "PE resource TEXT/IDR_OPTION_DESC_JSON").to_owned(),
                        "IDR_OPTION_DESC_JSON".to_owned(),
                        data.to_vec(),
                        None,
                        PatchTarget::ReadOnly,
                    );
                }
            }
            ResName::Number(142) => {
                let clean = trim_trailing_nul(data);
                if std::str::from_utf8(clean).is_ok() {
                    push(
                        "license.txt".to_owned(),
                        tr!("PE 资源 TEXT/142（引擎许可证）", "PE resource TEXT/142 (engine license)").to_owned(),
                        tr!("吉里吉里 Z 内嵌许可证文本", "Embedded KiriKiri Z license text").to_owned(),
                        clean.to_vec(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf8 { nul_terminated: nul8 }),
                    );
                } else {
                    push(
                        "text_142.bin".to_owned(),
                        tr!("PE 资源 TEXT/142（非明文或已加密）", "PE resource TEXT/142 (non-plain or encrypted)").to_owned(),
                        format!("{exe_name} TEXT/142"),
                        data.to_vec(),
                        None,
                        PatchTarget::ReadOnly,
                    );
                }
            }
            other => {
                let source = format!("PE 资源 TEXT/{other}");
                let detail = format!("{exe_name} TEXT/{other}");
                if let Some(s) = decode_plain_utf8(data) {
                    push(
                        format!("text_{other}.txt"),
                        source,
                        detail,
                        s.as_bytes().to_vec(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf8 { nul_terminated: nul8 }),
                    );
                } else if let Some(s) = decode_utf16le_text(data) {
                    push(
                        format!("text_{other}.txt"),
                        source,
                        detail,
                        s.into_bytes(),
                        Some(Codepage::Utf8),
                        text_patch(PeWireEncoding::Utf16Le { bom: has_bom16, nul_terminated: nul16 }),
                    );
                } else {
                    push(format!("text_{other}.bin"), source, detail, data.to_vec(), None, PatchTarget::ReadOnly);
                }
            }
        }
    }

    // 4. KrKr2 尾部内嵌配置区 XOPT_EMBED_AREA_。
    if let Some(xopt) = parse_krkr2_xopt(overlay) {
        push(
            "embedded_options.cf".to_owned(),
            tr!("exe 尾部内嵌配置区 XOPT_EMBED_AREA_", "exe overlay embedded options XOPT_EMBED_AREA_").to_owned(),
            tr!("吉里吉里 2 写入 exe 附加区的内嵌配置与受保护选项表", "Embedded options and protected list appended to the KiriKiri 2 exe").to_owned(),
            xopt,
            Some(Codepage::Utf8),
            PatchTarget::Krkr2Xopt,
        );
    }

    // 5. 经典 Cxdec 编进 exe 的 zlib 压缩内置模块（仅扫描 `.exe` 非代码段；Hxv4 exe 已有 BOOTSTRAP 与插件 DLL 跳过）。
    if !handled_bootstrap && crate::game::ext_of(&exe_name) == "exe" {
        let mut mods: Vec<Vec<u8>> = Vec::new();
        for sec in img.sections.iter().filter(|s| !(s.executable && (s.name.eq_ignore_ascii_case(".text") || s.name.eq_ignore_ascii_case("CODE")))) {
            mods.extend(crate::keys::modules(img.data(sec)));
        }
        let multi = mods.len() > 1;
        for (idx, module) in mods.into_iter().enumerate() {
            let fname = if multi { format!("embedded_module_{idx}.dll") } else { "embedded_module.dll".to_owned() };
            push(
                fname,
                trf!("exe 内嵌 zlib 压缩模块 #{idx}", "exe embedded zlib module #{idx}"),
                tr!("编译进 exe 内的 zlib 压缩 DLL 模块（常含 Cxdec 过滤器）", "zlib-compressed DLL module embedded in the exe (often holds Cxdec filter)")
                    .to_owned(),
                module,
                None,
                PatchTarget::ReadOnly,
            );
        }
    }

    // 去重重名（极端情况）并排序：`startup.tjs` 置顶，其余按字母序。
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for f in &mut files {
        let key = f.name.to_ascii_lowercase();
        let count = seen.entry(key).or_insert(0);
        if *count > 0 {
            let suffix = *count;
            f.name = match f.name.rsplit_once('.') {
                Some((stem, ext)) => format!("{stem}_{suffix}.{ext}"),
                None => format!("{}_{suffix}", f.name),
            };
        }
        *count += 1;
    }
    files.sort_by(|a, b| {
        let rank = |n: &str| u8::from(!n.eq_ignore_ascii_case("startup.tjs"));
        rank(&a.name).cmp(&rank(&b.name)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    files
}

const EMBEDDED_CACHE_MAGIC: &[u8] = b"VEMB0003";
/// 单游戏内嵌载荷总字节超过此上限（如超大 EVB 虚拟包）时跳过落盘缓存，避免挤占缓存池。
const EMBEDDED_CACHE_MAX_BYTES: usize = 16 << 20;

#[derive(serde::Serialize, serde::Deserialize)]
enum CachedPatchTarget {
    PeResource {
        kind: ResName,
        name: ResName,
        lang: u16,
        encoding: PeWireEncoding,
    },
    Hxv4Startup {
        lang: u16,
        startup_dir: String,
        #[serde(with = "serde_bytes")]
        salt: Vec<u8>,
    },
    Krkr2Xopt,
    ReadOnly,
}

impl From<&PatchTarget> for CachedPatchTarget {
    fn from(p: &PatchTarget) -> Self {
        match p {
            PatchTarget::PeResource { kind, name, lang, encoding } => {
                Self::PeResource { kind: kind.clone(), name: name.clone(), lang: *lang, encoding: encoding.clone() }
            }
            PatchTarget::Hxv4Startup { lang, startup_dir, salt } => Self::Hxv4Startup { lang: *lang, startup_dir: startup_dir.clone(), salt: salt.clone() },
            PatchTarget::Krkr2Xopt => Self::Krkr2Xopt,
            PatchTarget::ReadOnly => Self::ReadOnly,
        }
    }
}

impl From<CachedPatchTarget> for PatchTarget {
    fn from(c: CachedPatchTarget) -> Self {
        match c {
            CachedPatchTarget::PeResource { kind, name, lang, encoding } => Self::PeResource { kind, name, lang, encoding },
            CachedPatchTarget::Hxv4Startup { lang, startup_dir, salt } => Self::Hxv4Startup { lang, startup_dir, salt },
            CachedPatchTarget::Krkr2Xopt => Self::Krkr2Xopt,
            CachedPatchTarget::ReadOnly => Self::ReadOnly,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedFile {
    exe: PathBuf,
    exe_name: String,
    name: String,
    source: String,
    detail: String,
    #[serde(with = "serde_bytes")]
    bytes: Vec<u8>,
    read_encoding: Option<String>,
    patch: CachedPatchTarget,
    patch_note: Option<String>,
}

impl From<&EmbeddedFile> for CachedFile {
    fn from(f: &EmbeddedFile) -> Self {
        Self {
            exe: f.exe.clone(),
            exe_name: f.exe_name.clone(),
            name: f.name.clone(),
            source: f.source.clone(),
            detail: f.detail.clone(),
            bytes: (*f.bytes).clone(),
            read_encoding: f.read_encoding.map(|c| c.name().to_owned()),
            patch: CachedPatchTarget::from(&f.patch),
            patch_note: f.patch_note.clone(),
        }
    }
}

impl From<CachedFile> for EmbeddedFile {
    fn from(c: CachedFile) -> Self {
        Self {
            exe: c.exe,
            exe_name: c.exe_name,
            name: c.name,
            source: c.source,
            detail: c.detail,
            bytes: Arc::new(c.bytes),
            read_encoding: c.read_encoding.and_then(|s| Codepage::parse(&s).ok()),
            patch: PatchTarget::from(c.patch),
            patch_note: c.patch_note,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedGroup {
    exe: PathBuf,
    exe_name: String,
    storage: String,
    files: Vec<CachedFile>,
}

impl From<&EmbeddedGroup> for CachedGroup {
    fn from(g: &EmbeddedGroup) -> Self {
        Self { exe: g.exe.clone(), exe_name: g.exe_name.clone(), storage: g.storage.clone(), files: g.files.iter().map(CachedFile::from).collect() }
    }
}

impl From<CachedGroup> for EmbeddedGroup {
    fn from(c: CachedGroup) -> Self {
        Self { exe: c.exe, exe_name: c.exe_name, storage: c.storage, files: c.files.into_iter().map(EmbeddedFile::from).collect() }
    }
}

fn scan_candidates(root: &Path) -> Vec<(PathBuf, bool)> {
    let mut dirs = vec![root.to_path_buf()];
    for sub in ["plugin", "plugins"] {
        let p = root.join(sub);
        if p.is_dir() {
            dirs.push(p);
        }
    }
    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let ext = crate::game::ext_of(&p.to_string_lossy());
            let is_exe = ext == "exe";
            if (is_exe && dir == root) || matches!(ext.as_str(), "dll" | "tpm") {
                candidates.push((p, is_exe));
            }
        }
    }
    // 引擎 `.exe` 排在前面，其余按相对路径排序。
    candidates.sort_by(|a, b| (!a.1).cmp(&(!b.1)).then_with(|| a.0.cmp(&b.0)));
    candidates
}

fn embedded_cache_key(root: &Path, candidates: &[(PathBuf, bool)]) -> (vnab_core::cache::Scope<'static>, String) {
    let scope = vnab_core::cache::Scope::Engine { engine: "krkr", bucket: vnab_core::cache::kind::INDEX };
    let mut st = vnab_core::cache::Stamp::for_scope(scope, 3);
    st.str("embedded");
    st.bool(vnab_core::i18n::zh());
    st.path(root);
    st.u64(candidates.len() as u64);
    for (p, is_exe) in candidates {
        st.bool(*is_exe);
        st.file(p);
        if let Some(crack) = vnab_core::unpack::sibling_crack_path(p) {
            st.bool(true);
            st.file(&crack);
        } else {
            st.bool(false);
        }
    }
    (scope, st.finish_hex())
}

fn candidate_stamp(path: &Path, is_exe: bool, zh: bool) -> String {
    let scope = vnab_core::cache::Scope::Engine { engine: "krkr", bucket: vnab_core::cache::kind::INDEX };
    let mut st = vnab_core::cache::Stamp::for_scope(scope, 3);
    st.str("embedded_one");
    st.bool(zh);
    st.bool(is_exe);
    st.path(path);
    st.file(path);
    if let Some(crack) = vnab_core::unpack::sibling_crack_path(path) {
        st.bool(true);
        st.file(&crack);
    } else {
        st.bool(false);
    }
    st.finish_hex()
}

/// 单游戏目录的内嵌文件增量扫描缓存：仅重解析新增、修改或同级 `.crack` 发生变化的 PE。
#[derive(Default)]
pub struct ScanCache {
    root_key: String,
    entries: std::collections::HashMap<PathBuf, (String, Option<EmbeddedGroup>)>,
    groups: Arc<Vec<EmbeddedGroup>>,
}

impl ScanCache {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root_key.is_empty()
    }
}

fn scan_one_pe(root: &Path, pe_path: &Path, is_exe: bool, zh: bool) -> Result<Option<EmbeddedGroup>> {
    vnab_core::i18n::with_zh(zh, || {
        let Some(crate::pe::PeWithOverlay { pe: pe_bytes, overlay, origin }) =
            crate::pe::read_pe_with_overlay_wrapped(pe_path, if is_exe { OVERLAY_PROBE } else { 0 })?
        else {
            return Ok(None);
        };
        let evb_files = if is_exe {
            let file = std::fs::File::open(pe_path).with_context(|| trf!("无法打开 {}", "Cannot open {}", pe_path.display()))?;
            let meta = file.metadata().with_context(|| trf!("无法读取元数据 {}", "Cannot read metadata for {}", pe_path.display()))?;
            if meta.len() >= 0x40 {
                // SAFETY: read-only memory map of an immutable PE file for static EVB extraction.
                let map = unsafe { memmap2::Mmap::map(&file) }.with_context(|| trf!("无法内存映射 {}", "Cannot memory-map {}", pe_path.display()))?;
                vnab_core::unpack::read_evb(&map)?
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        if is_exe {
            let is_engine = !evb_files.is_empty()
                || vnab_core::pe::PeImage::parse(pe_bytes.clone())?.is_some_and(|pe| vnab_core::engine::Engine::pe_evidence(&crate::engine::KrkrEngine, &pe))
                || Image::parse(&pe_bytes).is_some_and(|img| {
                    img.resource(Id::Number(10), Id::Name("STARTUP.TJS")).is_some()
                        || img.resource(Id::Number(10), Id::Name("BOOTSTRAP")).is_some()
                        || img.resource(Id::Name("TEXT"), Id::Number(127)).is_some()
                });
            if !is_engine {
                return Ok(None);
            }
        }
        let mut files = extract_from_pe_opts(pe_path, &pe_bytes, &overlay, &origin);
        let exe_name = crate::game::file_name(pe_path);
        for evb in evb_files {
            let clean_name = evb.path.trim_start_matches(['\\', '/']).replace('\\', "/");
            if clean_name.is_empty() {
                continue;
            }
            files.push(EmbeddedFile {
                exe: pe_path.to_path_buf(),
                exe_name: exe_name.clone(),
                name: clean_name,
                source: tr!("Enigma Virtual Box 虚拟文件 (EVB)", "Enigma Virtual Box virtual file (EVB)").to_owned(),
                detail: format!("EVB://{}", evb.path),
                bytes: Arc::new(evb.data),
                read_encoding: None,
                patch: PatchTarget::ReadOnly,
                patch_note: Some(tr!("只读（Enigma Virtual Box 虚拟文件）", "Read-only (Enigma Virtual Box virtual file)").to_owned()),
            });
        }
        if files.is_empty() {
            return Ok(None);
        }
        let rel = pe_path.strip_prefix(root).unwrap_or(pe_path).display().to_string();
        for f in &mut files {
            f.exe_name.clone_from(&rel);
        }
        let storage = rel.clone();
        Ok(Some(EmbeddedGroup { exe: pe_path.to_path_buf(), exe_name: rel, storage, files }))
    })
}

/// 若缓存命中且有效，直接返回该游戏目录已扫描出的 PE 内嵌文件组（零磁盘 PE 扫描）。
pub fn try_read_cached(root: &Path) -> Option<Vec<EmbeddedGroup>> {
    let candidates = scan_candidates(root);
    let (scope, key) = embedded_cache_key(root, &candidates);
    let raw = vnab_core::cache::read_bytes(scope, &key, EMBEDDED_CACHE_MAGIC)?;
    let wire: Vec<CachedGroup> = rmp_serde::from_slice(&raw).ok()?;
    Some(wire.into_iter().map(EmbeddedGroup::from).collect())
}

/// 增量扫描游戏目录里的 `.exe` / `.dll` / `.tpm` 内嵌文件：
/// 目录内全部候选 PE 的轻量指纹未变化时直接零开销复用内存结果；
/// 移入新 PE、脱壳生成 `.crack.exe` 或另存为新/改写 PE 时，仅重解析发生变化的候选文件并刷新磁盘缓存。
pub fn scan_incremental(root: &Path, cache: &mut ScanCache) -> Result<(Arc<Vec<EmbeddedGroup>>, usize)> {
    use rayon::prelude::*;

    let candidates = scan_candidates(root);
    let (scope, cache_key) = embedded_cache_key(root, &candidates);
    if !cache.root_key.is_empty() && cache.root_key == cache_key {
        return Ok((cache.groups.clone(), 0));
    }

    let zh = vnab_core::i18n::zh();
    // 磁盘缓存命中：冷启动或切回之前状态时直接载入并同步按文件粒度填充内存缓存。
    if let Some(raw) = vnab_core::cache::read_bytes(scope, &cache_key, EMBEDDED_CACHE_MAGIC)
        && let Ok(wire) = rmp_serde::from_slice::<Vec<CachedGroup>>(&raw)
    {
        let groups: Vec<EmbeddedGroup> = wire.into_iter().map(EmbeddedGroup::from).collect();
        let mut by_exe: std::collections::HashMap<PathBuf, EmbeddedGroup> = groups.iter().cloned().map(|g| (g.exe.clone(), g)).collect();
        let mut entries = std::collections::HashMap::with_capacity(candidates.len());
        for (p, is_exe) in &candidates {
            let st = candidate_stamp(p, *is_exe, zh);
            entries.insert(p.clone(), (st, by_exe.remove(p)));
        }
        let arc = Arc::new(groups);
        cache.root_key = cache_key;
        cache.entries = entries;
        cache.groups = arc.clone();
        return Ok((arc, 0));
    }

    // 仅重解析新增、修改或同级 `.crack` 变动的 PE，未变动的直接复用内存缓存。
    let mut dirty: Vec<(usize, PathBuf, bool, String)> = Vec::new();
    let mut resolved: Vec<(PathBuf, String, Option<EmbeddedGroup>)> = Vec::with_capacity(candidates.len());
    for (idx, (p, is_exe)) in candidates.iter().enumerate() {
        let st = candidate_stamp(p, *is_exe, zh);
        if let Some((old_st, old_grp)) = cache.entries.get(p)
            && *old_st == st
        {
            resolved.push((p.clone(), st, old_grp.clone()));
        } else {
            resolved.push((p.clone(), st.clone(), None));
            dirty.push((idx, p.clone(), *is_exe, st));
        }
    }

    let reparsed_count = dirty.len();
    let scanned_dirty: Vec<(usize, Option<EmbeddedGroup>)> = dirty
        .par_iter()
        .map(|(idx, pe_path, is_exe, _)| -> Result<(usize, Option<EmbeddedGroup>)> { Ok((*idx, scan_one_pe(root, pe_path, *is_exe, zh)?)) })
        .collect::<Result<_>>()?;
    for (idx, grp) in scanned_dirty {
        if let Some(slot) = resolved.get_mut(idx) {
            slot.2 = grp;
        }
    }

    let mut entries = std::collections::HashMap::with_capacity(resolved.len());
    let mut groups = Vec::new();
    for (p, st, grp) in resolved {
        if let Some(g) = &grp {
            groups.push(g.clone());
        }
        entries.insert(p, (st, grp));
    }

    let total_bytes: usize = groups.iter().flat_map(|g| &g.files).map(|f| f.bytes.len()).sum();
    if total_bytes <= EMBEDDED_CACHE_MAX_BYTES {
        let wire: Vec<CachedGroup> = groups.iter().map(CachedGroup::from).collect();
        if let Ok(encoded) = rmp_serde::to_vec(&wire) {
            let _ = vnab_core::cache::write_bytes_for(scope, &cache_key, EMBEDDED_CACHE_MAGIC, &encoded, root);
        }
    }

    let arc = Arc::new(groups);
    cache.root_key = cache_key;
    cache.entries = entries;
    cache.groups = arc.clone();
    Ok((arc, reparsed_count))
}

/// 扫描游戏目录里的引擎本体 `.exe` 及根目录 / `plugin` / `plugins` 下的 `.dll` / `.tpm`，返回内嵌的真实文件组。
pub fn scan(root: &Path) -> Result<Vec<EmbeddedGroup>> {
    let mut cache = ScanCache::default();
    let (groups, _) = scan_incremental(root, &mut cache)?;
    Ok(Arc::unwrap_or_clone(groups))
}

/// 内嵌文件回写后输出的修改版 exe/dll 路径：`workplace/archive/out/<rel_exe>`（绝不修改游戏原文件）。
pub fn out_exe_path(work: &Path, root: &Path, file: &EmbeddedFile) -> Result<PathBuf> {
    let rel_exe = file.exe.strip_prefix(root).unwrap_or(Path::new(&file.exe_name));
    let rel_str = rel_exe.to_string_lossy().replace('\\', "/");
    vnab_core::fsx::check_rel_path(&rel_str)?;
    Ok(vnab_core::workplace::ARCHIVE_OUT.under(work).join(rel_exe))
}

/// 若 `workplace/archive/out/<rel_exe>` 已存在，则从中读回当前内嵌文件的最新字节（用于再次打开或刷新预览时显示已保存的修改）。
pub fn read_patched_bytes(work: &Path, root: &Path, file: &EmbeddedFile) -> Option<Vec<u8>> {
    let out_exe = out_exe_path(work, root, file).ok()?;
    if !out_exe.is_file() {
        return None;
    }
    let (pe_bytes, overlay) = crate::pe::read_pe_with_overlay(&out_exe, OVERLAY_PROBE).ok()??;
    let files = extract_from_pe_opts(&out_exe, &pe_bytes, &overlay, &crate::pe::PeOrigin::Direct);
    files.into_iter().find(|f| f.name.eq_ignore_ascii_case(&file.name)).map(|f| (*f.bytes).clone())
}

/// 把编辑后的 `embedded_options.cf` 文本编码回 KrKr2 `XOPT_EMBED_AREA_` 负载字节。
fn encode_krkr2_xopt(text: &str) -> Vec<u8> {
    let mut segs: Vec<String> = vec![String::new()];
    let mut first_marker_seen = false;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let body = line.strip_prefix(";! ").or_else(|| line.strip_prefix("; ")).unwrap_or("");
        let is_marker =
            body.starts_with("受保护选项列表") || body.starts_with("protected options") || body.starts_with("附加选项段") || body.starts_with("extra options");
        if is_marker {
            if first_marker_seen || !segs[0].trim().is_empty() {
                segs.push(String::new());
            } else {
                // 第一段选项本身为空，直接进入第二段受保护列表。
                segs.push(String::new());
            }
            first_marker_seen = true;
            continue;
        }
        if let Some(cur) = segs.last_mut() {
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(line);
        }
    }
    let mut body = Vec::new();
    for (idx, s) in segs.iter().enumerate() {
        let trimmed = s.trim_matches('\n');
        if idx > 0 && trimmed.is_empty() {
            continue;
        }
        body.extend_from_slice(trimmed.as_bytes());
        body.push(0);
    }
    body.push(0);
    body
}

#[cfg(windows)]
mod win_res {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    use anyhow::{Result, bail, ensure};

    use crate::pe::ResName;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn BeginUpdateResourceW(p_file_name: *const u16, b_delete_existing_resources: i32) -> *mut core::ffi::c_void;
        fn UpdateResourceW(
            h_update: *mut core::ffi::c_void, lp_type: *const u16, lp_name: *const u16, w_language: u16, lp_data: *const core::ffi::c_void, cb: u32,
        ) -> i32;
        fn EndUpdateResourceW(h_update: *mut core::ffi::c_void, f_discard: i32) -> i32;
    }

    fn wide_os(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// 用 Win32 Resource Update API 替换副本 PE 文件中的单项资源。
    pub fn update_resource(path: &Path, kind: &ResName, name: &ResName, lang: u16, data: &[u8]) -> Result<()> {
        let cb = u32::try_from(data.len()).map_err(|_| anyhow::anyhow!("{}", tr!("资源体积超出 4 GiB 上限", "resource exceeds 4 GiB limit")))?;
        let path_w = wide_os(path.as_os_str());
        let kind_buf: Option<Vec<u16>> = match kind {
            ResName::Name(s) => Some(wide_str(&s.to_ascii_uppercase())),
            ResName::Number(n) => {
                ensure!(*n <= u32::from(u16::MAX), "{}", trf!("无效的整数资源类型 {n}", "invalid integer resource type {n}"));
                None
            }
        };
        let name_buf: Option<Vec<u16>> = match name {
            ResName::Name(s) => Some(wide_str(&s.to_ascii_uppercase())),
            ResName::Number(n) => {
                ensure!(*n <= u32::from(u16::MAX), "{}", trf!("无效的整数资源编号 {n}", "invalid integer resource id {n}"));
                None
            }
        };
        let kind_ptr = match (kind, &kind_buf) {
            (_, Some(w)) => w.as_ptr(),
            (ResName::Number(n), None) => (*n as usize) as *const u16,
            _ => unreachable!(),
        };
        let name_ptr = match (name, &name_buf) {
            (_, Some(w)) => w.as_ptr(),
            (ResName::Number(n), None) => (*n as usize) as *const u16,
            _ => unreachable!(),
        };

        // SAFETY: all pointers remain valid for the duration of the calls; on failure EndUpdateResourceW(h, 1) discards the update handle.
        unsafe {
            let h = BeginUpdateResourceW(path_w.as_ptr(), 0);
            if h.is_null() {
                bail!("{}", trf!("BeginUpdateResourceW 失败：{}", "BeginUpdateResourceW failed: {}", std::io::Error::last_os_error()));
            }
            let ok = UpdateResourceW(h, kind_ptr, name_ptr, lang, data.as_ptr().cast(), cb);
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                let _ = EndUpdateResourceW(h, 1);
                bail!("{}", trf!("UpdateResourceW 失败：{err}", "UpdateResourceW failed: {err}"));
            }
            if EndUpdateResourceW(h, 0) == 0 {
                bail!("{}", trf!("EndUpdateResourceW 失败：{}", "EndUpdateResourceW failed: {}", std::io::Error::last_os_error()));
            }
        }
        Ok(())
    }
}

/// 为内嵌文件回写准备宿主 PE 基底字节（返回 `(基底来源路径, 字节, 人类可读来源说明)`）：
/// 1. 优先复用已存在的目标 `out_exe`（累计对同一目标 PE 的多处修改）；
/// 2. 否则若工作区 `workplace/archive/out/<rel_exe>` 已存在则复用之；
/// 3. 否则若同级存在 `<stem>.crack.<ext>` 则以该脱壳副本为基底；
/// 4. 否则读取原文件，若原 `.exe` 带支持静态脱壳的壳（SteamStub / MPRESS / SdWrap / Enigma）则先在内存静态脱壳再回写。
///
/// 整个过程绝不修改游戏目录内的原文件。
fn load_patch_base_bytes(file: &EmbeddedFile, out_exe: &Path, work_out: &Path) -> Result<(PathBuf, Vec<u8>, String)> {
    if out_exe.is_file() && !vnab_core::pe_audit::is_same_file_path(out_exe, &file.exe) {
        let bytes = crate::fsx::read(out_exe).with_context(|| trf!("无法读取 {}", "cannot read {}", out_exe.display()))?;
        let label = if vnab_core::pe_audit::is_same_file_path(out_exe, work_out) {
            tr!("工作区副本（增量更新）", "Work copy (incremental)").to_owned()
        } else {
            tr!("目标文件（增量更新）", "Target PE (incremental)").to_owned()
        };
        return Ok((out_exe.to_path_buf(), bytes, label));
    }
    if work_out.is_file() && !vnab_core::pe_audit::is_same_file_path(work_out, &file.exe) {
        let bytes = crate::fsx::read(work_out).with_context(|| trf!("无法读取 {}", "cannot read {}", work_out.display()))?;
        return Ok((work_out.to_path_buf(), bytes, tr!("工作区副本", "Work copy").to_owned()));
    }
    if let Some(crack) = vnab_core::unpack::sibling_crack_path(&file.exe) {
        let bytes = crate::fsx::read(&crack).with_context(|| trf!("无法读取 {}", "cannot read {}", crack.display()))?;
        let cname = crack.file_name().map_or_else(|| ".crack.exe".to_owned(), |n| n.to_string_lossy().into_owned());
        return Ok((crack, bytes, trf!("同级已解壳副本 ({cname})", "Sibling unpacked copy ({cname})")));
    }
    let raw = crate::fsx::read(&file.exe).with_context(|| trf!("无法读取 {}", "cannot read {}", file.exe.display()))?;
    if file.exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        && let Some(packer) = vnab_core::unpack::detect(&raw)
        && packer.kind != vnab_core::unpack::PackerKind::EnigmaEvb
    {
        let unpacked = vnab_core::unpack::unpack(&raw).with_context(|| {
            trf!("无法为 {} 静态剥离 {} 壳以回写内嵌文件", "failed to statically unpack {} ({}) before patching embedded file", file.exe_name, packer.name)
        })?;
        let label = trf!("静态脱壳（{} {}）", "Static unpack ({} {})", packer.name, packer.version);
        return Ok((file.exe.clone(), unpacked.bytes, label));
    }
    Ok((file.exe.clone(), raw, tr!("原文件", "Original PE").to_owned()))
}

/// 将编辑后的内嵌文件写回到默认工作目录 `<workplace>/archive/out/<rel_exe>`。
/// 返回 `Ok(None)` 表示内容无变化无需写回。
#[cfg(test)]
pub fn patch_embedded_file(
    work: &Path, root: &Path, file: &EmbeddedFile, new_text: &str, read: Option<Codepage>, write: Option<Codepage>,
) -> Result<Option<PathBuf>> {
    let out_exe = out_exe_path(work, root, file)?;
    patch_embedded_file_to(work, root, file, &out_exe, new_text, read, write, &vnab_core::Task::silent())
}

/// 轻量 JSON 顶层结构完整性校验（检查引号闭合、花括号/方括号成对与非空内容）。
fn check_json_structure(s: &str) -> Result<()> {
    let trimmed = s.trim_start_matches('\u{FEFF}').trim();
    ensure!(trimmed.starts_with('{') || trimmed.starts_with('['), "{}", tr!("JSON 必须以 { 或 [ 开头", "JSON must start with { or ["));
    let mut stack: Vec<u8> = Vec::new();
    let mut in_str = false;
    let mut esc = false;
    for b in trimmed.bytes() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                ensure!(stack.pop() == Some(b), "{}", tr!("JSON 括号不匹配", "mismatched JSON brackets"));
            }
            _ => {}
        }
    }
    ensure!(!in_str, "{}", tr!("JSON 字符串未闭合", "unterminated JSON string"));
    ensure!(stack.is_empty(), "{}", tr!("JSON 括号未闭合", "unclosed JSON brackets"));
    Ok(())
}

/// 将编辑后的内嵌文件写回到指定输出路径 `out_exe`（可为工作目录或用户选择的目标 `.crack.exe`），
/// 写盘前自动执行 PE 结构与目标载荷深度审查，并向控制台输出规范化报告；审查失败则拒绝落盘。
#[allow(clippy::too_many_arguments)]
pub fn patch_embedded_file_to(
    work: &Path, root: &Path, file: &EmbeddedFile, out_exe: &Path, new_text: &str, read: Option<Codepage>, write: Option<Codepage>, task: &vnab_core::Task,
) -> Result<Option<PathBuf>> {
    ensure!(
        !vnab_core::pe_audit::is_same_file_path(out_exe, &file.exe),
        "{}",
        tr!(
            "拒绝覆盖原游戏可执行文件，请选择工作目录或其他文件名（如 xxx.crack.exe）",
            "Refusing to overwrite original executable; save to work folder or another filename (e.g. xxx.crack.exe)"
        )
    );
    let work_out = out_exe_path(work, root, file)?;
    let (base_src, base_bytes, base_label) = load_patch_base_bytes(file, out_exe, &work_out)?;
    let bases: Vec<&Path> = vec![work, root];
    let title = format!("{}\\{}", file.exe_name, file.name);

    match &file.patch {
        PatchTarget::ReadOnly => {
            bail!(
                "{}",
                tr!(
                    "此内嵌文件是只读载荷（二进制模块或外层有拼接壳），不能直接回写",
                    "This embedded file is read-only (binary module or wrapped executable) and cannot be patched directly"
                )
            );
        }
        PatchTarget::Krkr2Xopt => {
            let new_body = encode_krkr2_xopt(new_text);
            const MAGIC: &[u8] = b"XOPT_EMBED_AREA_";
            let img = Image::parse(&base_bytes).with_context(|| trf!("{} 不是有效的 PE", "{} is not a valid PE", base_src.display()))?;
            let pe_end = img.end().min(base_bytes.len());
            let overlay = base_bytes.get(pe_end..).unwrap_or_default();
            let at = crate::pe::find(overlay, MAGIC).context(tr!("未找到 XOPT_EMBED_AREA_ 区段", "XOPT_EMBED_AREA_ block not found"))?;
            let old_len = u32_at(overlay, at + MAGIC.len()).context(tr!("XOPT_EMBED_AREA_ 长度字段损坏", "damaged XOPT_EMBED_AREA_ size"))? as usize;
            let old_end = at + MAGIC.len() + 4 + old_len;
            ensure!(old_end <= overlay.len(), "{}", tr!("XOPT_EMBED_AREA_ 超出文件末尾", "XOPT_EMBED_AREA_ exceeds EOF"));
            if out_exe.is_file() && overlay.get(at + MAGIC.len() + 4..old_end) == Some(new_body.as_slice()) {
                return Ok(None);
            }
            let mut out = Vec::with_capacity(base_bytes.len() - old_len + new_body.len());
            out.extend_from_slice(&base_bytes[..pe_end + at + MAGIC.len()]);
            out.extend_from_slice(&(new_body.len() as u32).to_le_bytes());
            out.extend_from_slice(&new_body);
            out.extend_from_slice(&overlay[old_end..]);
            let stripped_sig = vnab_core::pe_audit::strip_stale_authenticode(&mut out);
            let csum_updated = vnab_core::pe_audit::recompute_checksum_if_nonzero(&mut out);

            let mut audit = vnab_core::pe_audit::audit_pe(Some(&base_bytes), &out, out_exe, &base_label, false, stripped_sig, csum_updated);
            audit.payload_note = Some(format!("XOPT_EMBED_AREA_ ({old_len} → {} B)", new_body.len()));
            let roundtrip_ok = Image::parse(&out).and_then(|im| parse_krkr2_xopt(out.get(im.end().min(out.len())..).unwrap_or_default())).is_some();
            if roundtrip_ok {
                audit.push_item(
                    tr!("XOPT 载荷回读", "XOPT payload check"),
                    vnab_core::pe_audit::AuditLevel::Ok,
                    trf!("XOPT_EMBED_AREA_ 长度 {} B 且结构合法", "XOPT_EMBED_AREA_ {} B valid", new_body.len()),
                );
            } else {
                audit.push_item(
                    tr!("XOPT 载荷回读", "XOPT payload check"),
                    vnab_core::pe_audit::AuditLevel::Error,
                    tr!("写回后的 XOPT_EMBED_AREA_ 无法回读解析", "failed to parse patched XOPT_EMBED_AREA_"),
                );
            }
            for rec in audit.to_log_records(&title, &bases) {
                task.put(rec);
            }
            if audit.has_errors() {
                bail!("{}", audit.first_error().unwrap_or_else(|| tr!("PE 自动审查未通过", "PE auto-audit failed")));
            }
            vnab_core::pe_audit::write_pe_output(out_exe, &file.exe, &out)?;
            Ok(Some(out_exe.to_path_buf()))
        }
        PatchTarget::Hxv4Startup { lang, startup_dir, salt } => {
            let bytecode = match crate::ops::from_text_opts(&file.name, &file.bytes, new_text, read, write, None, b"")? {
                Some(b) => b,
                None if !out_exe.is_file() => (*file.bytes).clone(),
                None => return Ok(None),
            };
            let tjs_audit = crate::tjs2::validate_bytecode(&bytecode)?;
            let encrypted = crate::hxv4::resource(&bytecode, startup_dir, salt);
            let old_len = file.bytes.len();
            patch_pe_resource_audited(
                &base_bytes,
                &base_label,
                out_exe,
                &ResName::Number(10),
                &ResName::Name("STARTUP.TJS".to_owned()),
                *lang,
                &encrypted,
                &title,
                &bases,
                task,
                |audit, check_bytes| {
                    audit.payload_note = Some(trf!(
                        "RCDATA/STARTUP.TJS (TJS2 {} → {} B · {} 对象 · reserve≥{})",
                        "RCDATA/STARTUP.TJS (TJS2 {} -> {} B · {} objs · reserve>={})",
                        old_len,
                        bytecode.len(),
                        tjs_audit.objects,
                        tjs_audit.min_reserve
                    ));
                    let decrypted = Image::parse(check_bytes)
                        .and_then(|im| im.resource(Id::Number(10), Id::Name("STARTUP.TJS")))
                        .map(|raw| crate::hxv4::resource(raw, startup_dir, salt));
                    match decrypted {
                        Some(plain) if plain == bytecode => {
                            match crate::tjs2::validate_bytecode(&plain) {
                                Ok(va) => audit.push_item(
                                    tr!("TJS2 字节码安全审查", "TJS2 bytecode safety"),
                                    vnab_core::pe_audit::AuditLevel::Ok,
                                    trf!(
                                        "{} 个对象（{} 个可执行 · {} 字 · 最低 reserve={} · 帧/跳转/常量池合法）",
                                        "{} objects ({} exec · {} words · min reserve={} · frames/jumps/pools valid)",
                                        va.objects,
                                        va.executable_objects,
                                        va.total_words,
                                        va.min_reserve
                                    ),
                                ),
                                Err(e) => audit.push_item(
                                    tr!("TJS2 字节码安全审查", "TJS2 bytecode safety"),
                                    vnab_core::pe_audit::AuditLevel::Error,
                                    format!("{e:#}"),
                                ),
                            }
                            match crate::keys::startup::verify_startup_bytecode(&plain) {
                                Ok(()) => audit.push_item(
                                    tr!("Hxv4 启动链校验", "Hxv4 bootstrap chain"),
                                    vnab_core::pe_audit::AuditLevel::Ok,
                                    tr!("解密回读一致 · _bootStrap 与 bootstrap 路径完整", "decrypted round-trip exact · _bootStrap & bootstrap path intact"),
                                ),
                                Err(e) => audit.push_item(
                                    tr!("Hxv4 启动链校验", "Hxv4 bootstrap chain"),
                                    vnab_core::pe_audit::AuditLevel::Warn,
                                    trf!("启动脚本结构已变化：{e:#}", "startup structure changed: {e:#}"),
                                ),
                            }
                            if let Err(e) = crate::tjs::decompile::source(&plain) {
                                audit.push_item(
                                    tr!("TJS2 反编译回环", "TJS2 decompile round-trip"),
                                    vnab_core::pe_audit::AuditLevel::Warn,
                                    trf!("回读反编译提示：{e:#}", "decompile note: {e:#}"),
                                );
                            }
                        }
                        _ => audit.push_item(
                            tr!("Hxv4 资源回读", "Hxv4 resource readback"),
                            vnab_core::pe_audit::AuditLevel::Error,
                            tr!("回写后解密 RCDATA/STARTUP.TJS 字节不一致", "decrypted RCDATA/STARTUP.TJS mismatch after patching"),
                        ),
                    }
                },
            )?;
            Ok(Some(out_exe.to_path_buf()))
        }
        PatchTarget::PeResource { kind, name, lang, encoding } => {
            let payload = match encoding {
                PeWireEncoding::Utf8 { nul_terminated } => {
                    let mut v = new_text.as_bytes().to_vec();
                    if *nul_terminated {
                        v.push(0);
                    }
                    v
                }
                PeWireEncoding::Utf16Le { bom, nul_terminated } => {
                    let mut v = Vec::with_capacity(new_text.len() * 2 + 4);
                    if *bom {
                        v.extend_from_slice(&[0xFF, 0xFE]);
                    }
                    for u in new_text.encode_utf16() {
                        v.extend_from_slice(&u.to_le_bytes());
                    }
                    if *nul_terminated {
                        v.extend_from_slice(&[0, 0]);
                    }
                    v
                }
                PeWireEncoding::RawText { nul_terminated } => {
                    let mut v = match crate::ops::from_text_opts(&file.name, &file.bytes, new_text, read, write, None, b"")? {
                        Some(b) => b,
                        None if !out_exe.is_file() => (*file.bytes).clone(),
                        None => return Ok(None),
                    };
                    if *nul_terminated && v.last() != Some(&0) {
                        v.push(0);
                    }
                    v
                }
            };
            if out_exe.is_file()
                && let Some(img) = Image::parse(&base_bytes)
            {
                let k_id = match kind {
                    ResName::Number(n) => Id::Number(*n),
                    ResName::Name(s) => Id::Name(s),
                };
                let n_id = match name {
                    ResName::Number(n) => Id::Number(*n),
                    ResName::Name(s) => Id::Name(s),
                };
                if img.resource(k_id, n_id) == Some(payload.as_slice()) {
                    return Ok(None);
                }
            }
            let res_label = format!("{kind}/{name}");
            let fname_low = file.name.to_ascii_lowercase();
            let text_snapshot = new_text.to_owned();
            patch_pe_resource_audited(&base_bytes, &base_label, out_exe, kind, name, *lang, &payload, &title, &bases, task, |audit, _| {
                audit.payload_note = Some(format!("PE {res_label} ({} B)", payload.len()));
                if fname_low.ends_with(".json") {
                    match check_json_structure(&text_snapshot) {
                        Ok(()) => audit.push_item(
                            tr!("JSON 结构审查", "JSON structure"),
                            vnab_core::pe_audit::AuditLevel::Ok,
                            tr!("JSON 括号与引号匹配", "JSON brackets & strings balanced"),
                        ),
                        Err(e) => audit.push_item(tr!("JSON 结构审查", "JSON structure"), vnab_core::pe_audit::AuditLevel::Error, format!("{e:#}")),
                    }
                } else if fname_low == "startup_path.txt" && text_snapshot.trim().is_empty() {
                    audit.push_item(
                        tr!("启动路径审查", "Startup path"),
                        vnab_core::pe_audit::AuditLevel::Error,
                        tr!("TEXT/127 启动路径不能为空", "TEXT/127 startup path cannot be empty"),
                    );
                }
            })?;
            Ok(Some(out_exe.to_path_buf()))
        }
    }
}

/// 剥离 PE 尾部附加数据，经 Win32 Resource API 更新资源、清理失效签名、重算非零 CheckSum，
/// 执行完整自动审查并输出控制台报告；全部审查通过后才原子落盘到 `out_exe`。
#[allow(clippy::too_many_arguments)]
fn patch_pe_resource_audited(
    base_bytes: &[u8], base_label: &str, out_exe: &Path, kind: &ResName, name: &ResName, lang: u16, payload: &[u8], title: &str, bases: &[&Path],
    task: &vnab_core::Task, inspect_payload: impl FnOnce(&mut vnab_core::pe_audit::PeAuditReport, &[u8]),
) -> Result<()> {
    #[cfg(not(windows))]
    {
        let _ = (base_bytes, base_label, out_exe, kind, name, lang, payload, title, bases, task, inspect_payload);
        bail!("{}", tr!("当前平台不支持 PE 资源回写（仅 Windows）", "PE resource patching is only supported on Windows"));
    }
    #[cfg(windows)]
    {
        use std::io::Write as _;
        let mut clean_base = base_bytes.to_vec();
        let stripped_pre = vnab_core::pe_audit::strip_stale_authenticode(&mut clean_base);
        let img = Image::parse(&clean_base).context(tr!("目标文件不是有效的 PE 映像", "target is not a valid PE image"))?;
        let pe_end = img.end().min(clean_base.len());
        let pe_body = &clean_base[..pe_end];
        let overlay = &clean_base[pe_end..];

        if let Some(parent) = out_exe.parent() {
            std::fs::create_dir_all(parent).with_context(|| trf!("无法创建目录 {}", "cannot create {}", parent.display()))?;
        }
        let stem = out_exe.file_name().map_or_else(|| "patched.exe".to_owned(), |n| n.to_string_lossy().into_owned());
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let tmp = out_exe.with_file_name(format!(".{stem}.{}.{nonce}.tmp", std::process::id()));
        std::fs::write(&tmp, pe_body).with_context(|| trf!("无法写入临时文件 {}", "cannot write temp file {}", tmp.display()))?;

        let res = (|| -> Result<()> {
            win_res::update_resource(&tmp, kind, name, lang, payload)?;
            let mut check = crate::fsx::read(&tmp)?;
            if !overlay.is_empty() {
                check.extend_from_slice(overlay);
            }
            let stripped_post = vnab_core::pe_audit::strip_stale_authenticode(&mut check);
            let csum_updated = vnab_core::pe_audit::recompute_checksum_if_nonzero(&mut check);
            if !overlay.is_empty() || stripped_post.is_some() || csum_updated.is_some() {
                let mut f = std::fs::File::create(&tmp)?;
                f.write_all(&check)?;
                f.flush()?;
            }

            let mut audit = vnab_core::pe_audit::audit_pe(Some(&clean_base), &check, out_exe, base_label, true, stripped_pre.or(stripped_post), csum_updated);
            let k_id = match kind {
                ResName::Number(n) => Id::Number(*n),
                ResName::Name(s) => Id::Name(s),
            };
            let n_id = match name {
                ResName::Number(n) => Id::Number(*n),
                ResName::Name(s) => Id::Name(s),
            };
            if Image::parse(&check).and_then(|im| im.resource(k_id, n_id)) == Some(payload) {
                audit.push_item(
                    tr!("目标资源回读", "Target resource readback"),
                    vnab_core::pe_audit::AuditLevel::Ok,
                    trf!("{kind}/{name} 回读 {} B 逐字节一致", "{kind}/{name} readback {} B exact match", payload.len()),
                );
            } else {
                audit.push_item(
                    tr!("目标资源回读", "Target resource readback"),
                    vnab_core::pe_audit::AuditLevel::Error,
                    trf!("回写后校验资源 {kind}/{name} 内容不一致", "patched resource {kind}/{name} verification mismatch"),
                );
            }
            inspect_payload(&mut audit, &check);
            for rec in audit.to_log_records(title, bases) {
                task.put(rec);
            }
            if audit.has_errors() {
                bail!("{}", audit.first_error().unwrap_or_else(|| tr!("PE 自动审查未通过", "PE auto-audit failed")));
            }
            Ok(())
        })();

        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if out_exe.exists() {
            let _ = std::fs::remove_file(out_exe);
        }
        std::fs::rename(&tmp, out_exe).with_context(|| trf!("无法写入 {}", "cannot write {}", out_exe.display()))?;
        Ok(())
    }
}

impl EmbeddedFile {
    /// 宿主是 `.exe` 还是 `.dll` / `.tpm`，给出精确的界面短标签。
    pub fn origin_label(&self) -> &'static str {
        origin_label_for(&self.exe_name)
    }
}

impl EmbeddedGroup {
    pub fn origin_label(&self) -> &'static str {
        origin_label_for(&self.exe_name)
    }
}

fn origin_label_for(name: &str) -> &'static str {
    match crate::game::ext_of(name).as_str() {
        "dll" => tr!("dll 内嵌", "dll embedded"),
        "tpm" => tr!("tpm 内嵌", "tpm embedded"),
        _ => tr!("exe 内嵌", "exe embedded"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造带自定义 RCDATA 与 TEXT 资源的最小 32 位 PE 映像，测试内嵌资源提取、VCL 窗体过滤与 XOPT 解析。
    fn pe_with_resources(rcdata: &[(&str, &[u8])], texts: &[(u32, &[u8])]) -> Vec<u8> {
        let mut pe = vec![0u8; 0x200];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x14Cu16.to_le_bytes()); // x86
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // 1 个节
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes()); // 可选头大小（SizeOfOptionalHeader）
        let opt = 0x98usize;
        pe[opt..opt + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes()); // 镜像基址（ImageBase）
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes()); // FileAlignment
        pe[opt + 40..opt + 42].copy_from_slice(&4u16.to_le_bytes()); // MajorOperatingSystemVersion
        pe[opt + 48..opt + 50].copy_from_slice(&4u16.to_le_bytes()); // MajorSubsystemVersion
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfHeaders
        pe[opt + 68..opt + 70].copy_from_slice(&2u16.to_le_bytes()); // Subsystem = WINDOWS_GUI
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes()); // 数据目录数（NumberOfRvaAndSizes）
        let rsrc_va = 0x1000u32;
        pe[opt + 96 + 2 * 8..opt + 96 + 2 * 8 + 4].copy_from_slice(&rsrc_va.to_le_bytes());

        // 构造 .rsrc 段内容
        let mut rsrc = Vec::<u8>::new();
        let mut strings = Vec::<u8>::new();
        let mut payloads = Vec::<u8>::new();
        type ResLeaf<'a> = (Option<&'a str>, Option<u32>, &'a [u8]);
        type ResType<'a> = (Option<&'a str>, Option<u32>, Vec<ResLeaf<'a>>);
        let mut types: Vec<ResType<'_>> = Vec::new();
        if !texts.is_empty() {
            types.push((Some("TEXT"), None, texts.iter().map(|&(id, b)| (None, Some(id), b)).collect()));
        }
        if !rcdata.is_empty() {
            types.push((None, Some(10), rcdata.iter().map(|&(n, b)| (Some(n), None, b)).collect()));
        }
        // 预先排布目录大小：root + type dirs + lang dirs + leaves
        let root_sz = 16 + types.len() * 8;
        let mut cursor = root_sz;
        let mut type_offs = Vec::new();
        let mut lang_offs = Vec::new();
        let mut leaf_offs = Vec::new();
        for (_, _, items) in &types {
            type_offs.push(cursor);
            cursor += 16 + items.len() * 8;
        }
        for (_, _, items) in &types {
            for _ in items {
                lang_offs.push(cursor);
                cursor += 16 + 8;
            }
        }
        for (_, _, items) in &types {
            for _ in items {
                leaf_offs.push(cursor);
                cursor += 16;
            }
        }
        let str_base = cursor;
        let mut push_str = |s: &str| -> u32 {
            let off = str_base + strings.len();
            let units: Vec<u16> = s.encode_utf16().collect();
            strings.extend((units.len() as u16).to_le_bytes());
            for u in units {
                strings.extend(u.to_le_bytes());
            }
            0x8000_0000 | (off as u32)
        };

        // 先收集字符串表偏移
        let mut type_ids = Vec::new();
        let mut item_ids = Vec::new();
        for (tname, tid, items) in &types {
            let id = match (tname, tid) {
                (Some(s), _) => push_str(s),
                (None, Some(n)) => *n,
                _ => 0,
            };
            type_ids.push(id);
            let mut ids = Vec::new();
            for (iname, iid, _) in items {
                let id = match (iname, iid) {
                    (Some(s), _) => push_str(s),
                    (None, Some(n)) => *n,
                    _ => 0,
                };
                ids.push(id);
            }
            item_ids.push(ids);
        }
        let data_base = str_base + strings.len();
        let mut payload_spans = Vec::new();
        for (_, _, items) in &types {
            for (_, _, data) in items {
                let off = data_base + payloads.len();
                payloads.extend_from_slice(data);
                payload_spans.push((rsrc_va + off as u32, data.len() as u32));
            }
        }

        // 写 root dir
        let n_named_types = types.iter().filter(|t| t.0.is_some()).count() as u16;
        let n_id_types = (types.len() as u16) - n_named_types;
        rsrc.extend([0u8; 12]);
        rsrc.extend(n_named_types.to_le_bytes());
        rsrc.extend(n_id_types.to_le_bytes());
        for (i, &id) in type_ids.iter().enumerate() {
            rsrc.extend(id.to_le_bytes());
            rsrc.extend((0x8000_0000u32 | type_offs[i] as u32).to_le_bytes());
        }
        // 写各 type dir
        let mut flat = 0usize;
        for (ti, (_, _, items)) in types.iter().enumerate() {
            let n_named = items.iter().filter(|x| x.0.is_some()).count() as u16;
            let n_id = (items.len() as u16) - n_named;
            rsrc.extend([0u8; 12]);
            rsrc.extend(n_named.to_le_bytes());
            rsrc.extend(n_id.to_le_bytes());
            for (ii, _) in items.iter().enumerate() {
                rsrc.extend(item_ids[ti][ii].to_le_bytes());
                rsrc.extend((0x8000_0000u32 | lang_offs[flat] as u32).to_le_bytes());
                flat += 1;
            }
        }
        // 写各 lang dir
        for &leaf in leaf_offs.iter().take(flat) {
            rsrc.extend([0u8; 12]);
            rsrc.extend(0u16.to_le_bytes());
            rsrc.extend(1u16.to_le_bytes());
            rsrc.extend(1041u32.to_le_bytes());
            rsrc.extend((leaf as u32).to_le_bytes());
        }
        // 写各 leaf
        for &(rva, len) in &payload_spans {
            rsrc.extend(rva.to_le_bytes());
            rsrc.extend(len.to_le_bytes());
            rsrc.extend(0u32.to_le_bytes());
            rsrc.extend(0u32.to_le_bytes());
        }
        rsrc.extend(strings);
        rsrc.extend(payloads);

        let rsrc_vsz = rsrc.len() as u32;
        let rsrc_raw_sz = rsrc_vsz.next_multiple_of(0x200);
        let size_of_image = rsrc_va + rsrc_vsz.max(1).next_multiple_of(0x1000);
        pe[opt + 56..opt + 60].copy_from_slice(&size_of_image.to_le_bytes());
        pe[opt + 96 + 2 * 8 + 4..opt + 96 + 2 * 8 + 8].copy_from_slice(&rsrc_vsz.to_le_bytes());
        let sec = opt + 0xE0;
        pe[sec..sec + 8].copy_from_slice(b".rsrc\0\0\0");
        pe[sec + 8..sec + 12].copy_from_slice(&rsrc_vsz.to_le_bytes());
        pe[sec + 12..sec + 16].copy_from_slice(&rsrc_va.to_le_bytes());
        pe[sec + 16..sec + 20].copy_from_slice(&rsrc_raw_sz.to_le_bytes());
        pe[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sec + 36..sec + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes()); // INITIALIZED_DATA | READ
        rsrc.resize(rsrc_raw_sz as usize, 0);
        pe.extend(rsrc);
        pe
    }

    #[test]
    fn extracts_pe_resources_xopt_and_skips_vcl_forms() {
        let path_u16: Vec<u8> = "bres://./demo_dir/".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let plugin_u16: Vec<u8> = [0xFFu8, 0xFE].into_iter().chain("plugdir".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let pe = pe_with_resources(
            &[("PLUGIN", &plugin_u16), ("CUSTOM.TJS", b"var x = 1;"), ("TTVPMAINFORM", b"TPF0\x0cTTVPMainForm"), ("DVCLAL", b"12345678")],
            &[(127, &path_u16), (139, b"readencoding=\"Shift_JIS\"\ndebugwin=\"no\"\n\0"), (141, b"[{\"category\":\"sys\"}]"), (142, b"KiriKiri Z license")],
        );
        let mut xopt = b"XOPT_EMBED_AREA_".to_vec();
        let body = b"debugwin=\"no\"\0datapath,debug\0\0\0";
        xopt.extend((body.len() as u32).to_le_bytes());
        xopt.extend(body);

        let files = extract_from_pe(Path::new("demo.exe"), &pe, &xopt);
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["custom.tjs", "embedded.cf", "embedded_options.cf", "license.txt", "optiondesc.json", "plugin.txt", "startup_path.txt"]);
        let by_name = |n: &str| files.iter().find(|f| f.name == n).unwrap();
        assert_eq!(std::str::from_utf8(&by_name("startup_path.txt").bytes).unwrap(), "bres://./demo_dir/");
        assert_eq!(std::str::from_utf8(&by_name("embedded.cf").bytes).unwrap(), "readencoding=\"Shift_JIS\"\ndebugwin=\"no\"\n");
        assert!(std::str::from_utf8(&by_name("embedded_options.cf").bytes).unwrap().contains("datapath,debug"));
        assert!(by_name("embedded.cf").is_editable());
        assert!(by_name("startup_path.txt").is_editable());
        assert!(by_name("embedded_options.cf").is_editable());
    }

    #[test]
    fn patch_xopt_overlay_preserves_original_and_roundtrips() {
        let t = crate::samples::TempDir::new("xopt_patch");
        let work = t.0.join("work");
        let exe = t.0.join("demo.exe");
        let pe = pe_with_resources(&[], &[(139, b"debugwin=\"no\"\0")]);
        let mut raw = pe;
        raw.extend_from_slice(b"XOPT_EMBED_AREA_");
        let body = b"debugwin=\"no\"\0datapath,debug\0\0";
        raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
        raw.extend_from_slice(body);
        raw.extend_from_slice(b"TAIL_KEEP");
        std::fs::write(&exe, &raw).unwrap();

        let (pe_part, ov_part) = crate::pe::read_pe_with_overlay(&exe, OVERLAY_PROBE).unwrap().unwrap();
        let files = extract_from_pe(&exe, &pe_part, &ov_part);
        let xopt_file = files.iter().find(|f| f.name == "embedded_options.cf").unwrap();
        let edited = "debugwin=\"yes\"\n\n; 受保护选项列表（XOPT_EMBED_AREA_）\ndatapath\n";
        let out = patch_embedded_file(&work, &t.0, xopt_file, edited, None, None).unwrap().unwrap();
        // 原文件一字节不动。
        assert_eq!(std::fs::read(&exe).unwrap(), raw);
        // 输出文件在 archive/out 下，尾部非 XOPT 字节保留，重新解析读出新内容。
        let out_bytes = std::fs::read(&out).unwrap();
        assert!(out_bytes.ends_with(b"TAIL_KEEP"));
        let (pe2, ov2) = crate::pe::read_pe_with_overlay(&out, OVERLAY_PROBE).unwrap().unwrap();
        let files2 = extract_from_pe(&out, &pe2, &ov2);
        let x2 = files2.iter().find(|f| f.name == "embedded_options.cf").unwrap();
        let txt2 = std::str::from_utf8(&x2.bytes).unwrap();
        assert!(txt2.contains("debugwin=\"yes\""));
        assert!(txt2.contains("datapath"));
        assert!(!txt2.contains("datapath,debug"));
    }

    #[cfg(windows)]
    #[test]
    fn patch_pe_resource_updates_archive_out_and_preserves_overlay() {
        // 用系统当前运行的测试 exe 或合法 PE（构造的极简 PE 不含完整 OptionalHeader 校验，用本进程 exe 拷贝测 Win32 UpdateResourceW）。
        let self_exe = std::env::current_exe().unwrap();
        let t = crate::samples::TempDir::new("pe_res_patch");
        let work = t.0.join("work");
        let exe = t.0.join("game.exe");
        let mut raw = std::fs::read(&self_exe).unwrap();
        let marker = b"XP3_OVERLAY_TRAILER_TEST";
        raw.extend_from_slice(marker);
        std::fs::write(&exe, &raw).unwrap();

        let dummy = EmbeddedFile {
            exe: exe.clone(),
            exe_name: "game.exe".to_owned(),
            name: "embedded.cf".to_owned(),
            source: "PE TEXT/139".to_owned(),
            detail: String::new(),
            bytes: Arc::new(Vec::new()),
            read_encoding: Some(Codepage::Utf8),
            patch: PatchTarget::PeResource {
                kind: ResName::Name("TEXT".to_owned()),
                name: ResName::Number(139),
                lang: 1041,
                encoding: PeWireEncoding::Utf8 { nul_terminated: true },
            },
            patch_note: None,
        };
        let out = patch_embedded_file(&work, &t.0, &dummy, "readencoding=\"UTF-8\"\n", None, None).unwrap().unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), raw);
        let out_bytes = std::fs::read(&out).unwrap();
        assert!(out_bytes.ends_with(marker));
        let img = Image::parse(&out_bytes).unwrap();
        assert_eq!(img.resource(Id::Name("TEXT"), Id::Number(139)), Some(&b"readencoding=\"UTF-8\"\n\0"[..]));
        assert_eq!(read_patched_bytes(&work, &t.0, &dummy).as_deref(), Some(&b"readencoding=\"UTF-8\"\n"[..]));
    }

    #[test]
    fn pe_origin_controls_editability_and_notes() {
        let pe = pe_with_resources(&[], &[(139, b"readencoding=\"Shift_JIS\"\n\0")]);
        let exe = Path::new("game.exe");

        let unpacked = extract_from_pe_opts(exe, &pe, &[], &crate::pe::PeOrigin::StaticUnpacked("SteamStub v3.1 (x86)".to_owned()));
        let cf = unpacked.iter().find(|f| f.name == "embedded.cf").unwrap();
        assert!(cf.is_editable());
        assert!(cf.patch_note.as_deref().is_some_and(|s| s.contains("SteamStub")));

        let crack = extract_from_pe_opts(exe, &pe, &[], &crate::pe::PeOrigin::SiblingCrack(PathBuf::from("game.crack.exe")));
        let cf_crack = crack.iter().find(|f| f.name == "embedded.cf").unwrap();
        assert!(cf_crack.is_editable());
        assert!(cf_crack.patch_note.as_deref().is_some_and(|s| s.contains("game.crack.exe")));

        let soft = extract_from_pe_opts(exe, &pe, &[], &crate::pe::PeOrigin::SoftDenchi);
        let cf_soft = soft.iter().find(|f| f.name == "embedded.cf").unwrap();
        assert!(!cf_soft.is_editable());
        assert!(cf_soft.patch_note.as_deref().is_some_and(|s| s.contains("SoftDenchi")));
    }

    #[cfg(windows)]
    #[test]
    fn patch_embedded_file_uses_sibling_crack_without_touching_originals() {
        let self_exe = std::env::current_exe().unwrap();
        let t = crate::samples::TempDir::new("crack_patch");
        let work = t.0.join("work");
        let exe = t.0.join("game.exe");
        let crack = t.0.join("game.crack.exe");
        let orig_stub = b"MZ_STUB_ORIGINAL_UNTOUCHED";
        let crack_bytes = std::fs::read(&self_exe).unwrap();
        std::fs::write(&exe, orig_stub).unwrap();
        std::fs::write(&crack, &crack_bytes).unwrap();

        let dummy = EmbeddedFile {
            exe: exe.clone(),
            exe_name: "game.exe".to_owned(),
            name: "embedded.cf".to_owned(),
            source: "PE TEXT/139".to_owned(),
            detail: String::new(),
            bytes: Arc::new(Vec::new()),
            read_encoding: Some(Codepage::Utf8),
            patch: PatchTarget::PeResource {
                kind: ResName::Name("TEXT".to_owned()),
                name: ResName::Number(139),
                lang: 1041,
                encoding: PeWireEncoding::Utf8 { nul_terminated: true },
            },
            patch_note: None,
        };
        let out = patch_embedded_file(&work, &t.0, &dummy, "steam=\"no\"\n", None, None).unwrap().unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), orig_stub);
        assert_eq!(std::fs::read(&crack).unwrap(), crack_bytes);
        let out_bytes = std::fs::read(&out).unwrap();
        let img = Image::parse(&out_bytes).unwrap();
        assert_eq!(img.resource(Id::Name("TEXT"), Id::Number(139)), Some(&b"steam=\"no\"\n\0"[..]));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_patch_unpacked_embedded_cf() -> Result<()> {
        let mut tested = 0usize;
        for g in crate::samples::games() {
            for gr in scan(&g)? {
                let Some(pe_info) = crate::pe::read_pe_with_overlay_wrapped(&gr.exe, 0)? else { continue };
                if !matches!(pe_info.origin, crate::pe::PeOrigin::StaticUnpacked(_)) {
                    continue;
                }
                let Some(cf) = gr.files.iter().find(|f| f.name == "embedded.cf") else { continue };
                assert!(cf.is_editable(), "{} embedded.cf 应可修改", gr.exe.display());
                let t = crate::samples::TempDir::new("packed_cf_patch");
                let work = t.0.join("work");
                let exe_copy = t.0.join(&gr.exe_name);
                std::fs::copy(&gr.exe, &exe_copy)?;
                let mut f_copy = cf.clone();
                f_copy.exe = exe_copy.clone();
                let orig_text = std::str::from_utf8(&cf.bytes)?;
                let edited = format!(
                    "{orig_text}
; vnab_test_edit=1
"
                );
                let out =
                    patch_embedded_file(&work, &t.0, &f_copy, &edited, Some(Codepage::Utf8), Some(Codepage::Utf8))?.expect("patched exe should be produced");
                let out_bytes = std::fs::read(&out)?;
                // 输出应已是脱壳版 PE 且含修改后的 TEXT/139 资源。
                assert!(vnab_core::unpack::detect(&out_bytes).is_none(), "输出 exe 应已脱壳");
                let img = Image::parse(&out_bytes).expect("输出应为有效 PE");
                let res = img.resource(Id::Name("TEXT"), Id::Number(139)).expect("回读 TEXT/139 失败");
                assert!(std::str::from_utf8(trim_trailing_nul(res))?.contains("vnab_test_edit=1"));
                // 二次增量编辑（复用 workplace/archive/out/<exe>）也必须通过。
                let edited2 = format!(
                    "{edited}; vnab_test_edit=2
"
                );
                let out2 =
                    patch_embedded_file(&work, &t.0, &f_copy, &edited2, Some(Codepage::Utf8), Some(Codepage::Utf8))?.expect("second patch should succeed");
                assert_eq!(out2, out);
                let out2_bytes = std::fs::read(&out2)?;
                let img2 = Image::parse(&out2_bytes).expect("二次输出应为有效 PE");
                let res2 = img2.resource(Id::Name("TEXT"), Id::Number(139)).expect("二次回读 TEXT/139 失败");
                assert!(std::str::from_utf8(trim_trailing_nul(res2))?.contains("vnab_test_edit=2"));
                tested += 1;
            }
        }
        assert!(tested > 0, "VNAB_KRKR_SAMPLES 中未找到带静态可脱壳外壳且含 embedded.cf 的 exe");
        Ok(())
    }

    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_embedded_scan() -> Result<()> {
        for g in crate::samples::games() {
            let groups = scan(&g)?;
            let total: usize = groups.iter().map(|gr| gr.files.len()).sum();
            println!("{} ({} 组 / {} 个内嵌文件)", g.display(), groups.len(), total);
            for gr in &groups {
                for f in &gr.files {
                    println!("   {}  {}  {} B  ({})", gr.storage, f.name, f.bytes.len(), f.source);
                }
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn patch_embedded_file_to_custom_crack_and_refuses_original_overwrite() {
        let self_exe = std::env::current_exe().unwrap();
        let t = crate::samples::TempDir::new("emb_custom_crack");
        let work = t.0.join("work");
        let pe = std::fs::read(&self_exe).unwrap();
        let exe = t.0.join("game.exe");
        std::fs::write(&exe, &pe).unwrap();
        let dummy = EmbeddedFile {
            exe: exe.clone(),
            exe_name: "game.exe".to_owned(),
            name: "embedded.cf".to_owned(),
            source: "PE TEXT/139".to_owned(),
            detail: String::new(),
            bytes: Arc::new(b"steam=\"yes\"\n".to_vec()),
            read_encoding: Some(Codepage::Utf8),
            patch: PatchTarget::PeResource {
                kind: ResName::Name("TEXT".to_owned()),
                name: ResName::Number(139),
                lang: 1041,
                encoding: PeWireEncoding::Utf8 { nul_terminated: true },
            },
            patch_note: None,
        };
        // 拒绝直接覆盖原 exe。
        let err = patch_embedded_file_to(&work, &t.0, &dummy, &exe, "steam=\"no\"\n", None, None, &vnab_core::Task::silent()).unwrap_err();
        assert!(format!("{err:#}").contains("拒绝覆盖") || format!("{err:#}").contains("Refusing"));
        // 输出到同目录默认 .crack.exe 路径并通过自动审查。
        // 即使游戏目录已受 fsx::protect 写保护，用户显式选择的 .crack.exe 输出也必须放行（原 exe 仍严格保护）。
        vnab_core::fsx::protect(&t.0);
        let crack_out = t.0.join(vnab_core::pe_audit::default_crack_name(&exe));
        let out = patch_embedded_file_to(&work, &t.0, &dummy, &crack_out, "steam=\"no\"\n", None, None, &vnab_core::Task::silent()).unwrap().unwrap();
        assert_eq!(out, crack_out);
        assert_eq!(std::fs::read(&exe).unwrap(), pe);
        let out_bytes = std::fs::read(&crack_out).unwrap();
        let img = Image::parse(&out_bytes).unwrap();
        assert_eq!(img.resource(Id::Name("TEXT"), Id::Number(139)), Some(&b"steam=\"no\"\n\0"[..]));
    }

    #[test]
    fn scan_incremental_detects_added_modified_and_sibling_crack_pes() {
        let t = crate::samples::TempDir::new("embedded_inc");
        let pe_a = pe_with_resources(&[], &[(127, b"data.xp3\0"), (139, b"mode=1\0")]);
        let exe_a = t.0.join("game_a.exe");
        std::fs::write(&exe_a, &pe_a).unwrap();

        let mut cache = ScanCache::default();
        let (g1, n1) = scan_incremental(&t.0, &mut cache).unwrap();
        assert_eq!(n1, 1);
        assert_eq!(g1.len(), 1);
        assert_eq!(g1[0].exe_name, "game_a.exe");

        // 无变更时命中内存缓存，零重解析。
        let (g2, n2) = scan_incremental(&t.0, &mut cache).unwrap();
        assert_eq!(n2, 0);
        assert_eq!(g2.len(), 1);

        // 移入新 PE（模拟新复制或脱壳生成 .crack.exe）：仅增量重解析新增文件。
        let pe_b = pe_with_resources(&[], &[(127, b"data2.xp3\0"), (139, b"mode=2\0")]);
        let exe_b = t.0.join("game_b.exe");
        std::fs::write(&exe_b, &pe_b).unwrap();
        let (g3, n3) = scan_incremental(&t.0, &mut cache).unwrap();
        assert_eq!(n3, 1);
        assert_eq!(g3.len(), 2);
        assert!(g3.iter().any(|g| g.exe_name == "game_b.exe"));

        // 为 game_a.exe 生成同级 game_a.crack.exe：同时重解析 game_a.crack.exe 与 game_a.exe（不再漏掉任一方）。
        let pe_crack = pe_with_resources(&[], &[(127, b"data_crack.xp3\0"), (139, b"mode=crack\0")]);
        let exe_a_crack = t.0.join("game_a.crack.exe");
        std::fs::write(&exe_a_crack, &pe_crack).unwrap();
        let (g4, n4) = scan_incremental(&t.0, &mut cache).unwrap();
        assert_eq!(n4, 2);
        assert_eq!(g4.len(), 3);
        let grp_a = g4.iter().find(|g| g.exe_name == "game_a.exe").unwrap();
        assert_eq!(grp_a.files.iter().find(|f| f.name == "startup_path.txt").unwrap().bytes.as_slice(), b"data_crack.xp3");
        let grp_crack = g4.iter().find(|g| g.exe_name == "game_a.crack.exe").unwrap();
        assert_eq!(grp_crack.files.iter().find(|f| f.name == "startup_path.txt").unwrap().bytes.as_slice(), b"data_crack.xp3");

        // 修改已有 PE（模拟另存为覆盖）：仅重解析被改写文件，内容实时更新。
        let pe_b2 = pe_with_resources(&[], &[(127, b"updated_b1.xp3\0"), (139, b"mode=2b\0")]);
        std::fs::write(&exe_b, &pe_b2).unwrap();
        // PE测试样本长度相同；显式推进mtime，避免快速写入落在同一文件系统时钟刻度。
        let file = std::fs::OpenOptions::new().write(true).open(&exe_b).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(1)).unwrap();
        drop(file);
        let (g5, n5) = scan_incremental(&t.0, &mut cache).unwrap();
        assert_eq!(n5, 1);
        let grp_b = g5.iter().find(|g| g.exe_name == "game_b.exe").unwrap();
        assert_eq!(grp_b.files.iter().find(|f| f.name == "startup_path.txt").unwrap().bytes.as_slice(), b"updated_b1.xp3");

        // 移除 PE：自动同步清除。
        std::fs::remove_file(&exe_b).unwrap();
        let (g6, n6) = scan_incremental(&t.0, &mut cache).unwrap();
        assert_eq!(n6, 0);
        assert_eq!(g6.len(), 2);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_scan_real_packed_and_crack_pair() -> Result<()> {
        let mut checked = 0usize;
        for g in crate::samples::games() {
            let Ok(rd) = std::fs::read_dir(&g) else { continue };
            let mut pairs = Vec::new();
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let low = name.to_ascii_lowercase();
                if let Some(stem) = low.strip_suffix(".crack.exe") {
                    let orig = format!("{stem}.exe");
                    if g.join(&orig).is_file() {
                        pairs.push((orig, name));
                    }
                }
            }
            for (orig, crack) in pairs {
                let groups = scan(&g)?;
                for target in [orig.as_str(), crack.as_str()] {
                    let grp = groups
                        .iter()
                        .find(|gr| gr.exe_name.eq_ignore_ascii_case(target))
                        .unwrap_or_else(|| panic!("{target} 未识别出内嵌文件（共 {} 组）", groups.len()));
                    let names: Vec<&str> = grp.files.iter().map(|f| f.name.as_str()).collect();
                    println!("OK {target}: {} files -> {names:?}", grp.files.len());
                    assert!(!grp.files.is_empty(), "{target} expected embedded files");
                }
                checked += 1;
            }
        }
        assert!(checked > 0, "VNAB_KRKR_SAMPLES 中未找到同时含 <stem>.exe 与 <stem>.crack.exe 的样本目录");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_patch_hxv4_startup_tjs_and_audit() -> Result<()> {
        let mut tested = 0usize;
        for g in crate::samples::games() {
            for gr in scan(&g)? {
                let Some(st) = gr.files.iter().find(|f| f.name.eq_ignore_ascii_case("startup.tjs") && matches!(f.patch, PatchTarget::Hxv4Startup { .. }))
                else {
                    continue;
                };
                let (src, _) = crate::ops::to_text_opts(&st.name, &st.bytes, None, None, b"")?;
                let edited = if let Some(s) = src.find("function linkfail(arg0) {")
                    && let Some(e) = src[s..].find("\n\tfunction autopath")
                {
                    format!("{}function linkfail(arg0) {{\n\t}}\n{}", &src[..s], &src[s + e..])
                } else {
                    format!("{src}\n")
                };
                let t = crate::samples::TempDir::new("hxv4_startup_patch");
                let work = t.0.join("work");
                let exe_copy = t.0.join(&gr.exe_name);
                std::fs::copy(&gr.exe, &exe_copy)?;
                let mut f_copy = st.clone();
                f_copy.exe = exe_copy.clone();
                let crack_out = t.0.join(vnab_core::pe_audit::default_crack_name(&exe_copy));
                let out = patch_embedded_file_to(&work, &t.0, &f_copy, &crack_out, &edited, None, None, &vnab_core::Task::silent())?
                    .expect("patched Hxv4 exe should be written");
                assert_eq!(out, crack_out);
                let out_bytes = std::fs::read(&crack_out)?;
                let img = Image::parse(&out_bytes).expect("valid patched PE");
                let bres = crate::keys::startup::decrypt_bres(&img).expect("Hxv4 decrypt_bres must succeed on patched exe");
                let va = crate::tjs2::validate_bytecode(&bres.startup_tjs)?;
                assert!(va.min_reserve >= 2, "min_reserve must be >= 2, got {}", va.min_reserve);
                println!("OK {}: {} objects, min_reserve={}, {} B -> {} B", gr.exe_name, va.objects, va.min_reserve, st.bytes.len(), bres.startup_tjs.len());
                tested += 1;
                break;
            }
        }
        assert!(tested > 0, "VNAB_KRKR_SAMPLES 中未找到带 Hxv4 STARTUP.TJS 的 exe");
        Ok(())
    }
}
