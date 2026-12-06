//! PE 文件静态检测与加壳分析预览页（`PE 检测` 标签 + 右侧 Studio 元数据检视面板 + `Hex` 切换）。
//!
//! 引擎中立：按真实 PE 头（`MZ` + `PE\0\0`）自动识别任意 `.exe` / `.dll` / `.tpm` / `.ocx` / `.sys`，
//! 展示加壳/保护特征（含一键脱壳与脱壳另存为）、基础头信息、校验和、安全特性、版本信息、附加区、
//! 节表（含 RWX 标记与香农熵）、可展开的导入表、导出表、数据目录与资源类型，同时保留引擎提供的内嵌文件摘要。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{prelude::*, *};
use vnab_core::browse::{Body, Content, Loc};
use vnab_core::engine::Game;
use vnab_core::inspect::InspectReport;
use vnab_core::log::size;
use vnab_core::unpack::pe_inspect::{self, PackerLevel, PeReport};

use super::{Preview, tip};
use crate::app::Browser;
use crate::theme::*;

/// 解码线程生成的 PE 静态检测结果（随预览缓存）。
pub type Analysis = Result<PeReport, String>;

/// PE 检测页交互状态。
pub struct PeView {
    pub report: Arc<Analysis>,
    pub scroll: ScrollHandle,
    pub inspect: Option<InspectReport>,
    /// 已展开查看函数明细的导入 DLL 下标集合。
    pub expanded_imports: HashSet<usize>,
}

/// 解析预览项对应的磁盘 PE 路径（仅认 `Loc::Path` 或引擎声明为可展开内嵌容器的根目录文件，不匹配封包内同名成员）。
#[must_use]
pub(crate) fn disk_path(loc: &Loc, game: Option<&Arc<dyn Game>>, content_name: &str) -> Option<PathBuf> {
    match loc {
        Loc::Path(p) if p.is_file() => Some(p.clone()),
        Loc::Engine(e) if e.is_container() && !content_name.contains(['/', '\\']) => {
            let p = game?.root().join(content_name);
            p.is_file().then_some(p)
        }
        _ => None,
    }
}

/// 尝试在解码线程对二进制 / 信息预览执行 PE 静态分析（严格按 `MZ` + `PE\0\0` 魔数识别，非 PE 返回 `None`）。
#[must_use]
pub fn analyze(loc: &Loc, game: Option<&Arc<dyn Game>>, content: &Content) -> Option<Arc<Analysis>> {
    if !matches!(content.body, Body::Info(_) | Body::Text { .. }) || content.edit.is_some() {
        return None;
    }
    // 优先使用磁盘路径（通过只读 Mmap 解析完整 PE，避免 64 KiB 预览截断导致无法读取节表/资源/附加区）。
    if let Some(p) = disk_path(loc, game, &content.name) {
        let mut head = [0u8; 4096];
        if let Ok(mut f) = std::fs::File::open(&p) {
            use std::io::Read as _;
            if let Ok(n) = f.read(&mut head)
                && pe_inspect::looks_like_pe(&head[..n])
            {
                return Some(Arc::new(pe_inspect::inspect_file(&p).map_err(|e| format!("{e:#}"))));
            }
        }
    }
    // 内存中的 PE（如从封包或 exe 内嵌资源提取出的 DLL）直接按字节解析。
    if pe_inspect::looks_like_pe(&content.bytes) {
        return Some(Arc::new(pe_inspect::inspect_bytes(&content.bytes, None).map_err(|e| format!("{e:#}"))));
    }
    None
}

/// 挂载 PE 检测状态到预览对象。
pub fn attach(p: &mut Preview, analysis: Arc<Analysis>) {
    let inspect = analysis.as_ref().as_ref().ok().map(PeReport::to_inspect_report);
    p.pe = Some(PeView { report: analysis, scroll: ScrollHandle::new(), inspect, expanded_imports: HashSet::new() });
}

/// 切换界面语言后重建右侧 Studio PE 元数据报告。
pub fn refresh_language(p: &mut Preview) {
    if let Some(v) = &mut p.pe
        && let Ok(rep) = v.report.as_ref()
    {
        v.inspect = Some(rep.to_inspect_report());
    }
}

/// 生成供右键菜单复制的纯文本 PE 摘要。
fn summary_text(rep: &PeReport) -> String {
    let export_count = rep.exports.as_ref().map_or(0, |e| e.total);
    let mut lines = vec![
        format!("{} · {} · {}", rep.arch, rep.file_kind, rep.subsystem_name),
        trf!("入口 RVA：0x{:08X}  映像基址：0x{:X}", "Entry RVA: 0x{:08X}  ImageBase: 0x{:X}", rep.entry_point, rep.image_base),
        trf!("区段：{}  导入：{}  导出：{export_count}", "Sections: {}  Imports: {}  Exports: {export_count}", rep.sections.len(), rep.imports.len()),
    ];
    if let Some(pk) = &rep.unpackable {
        lines.push(trf!("可脱壳：{} {}", "Unpackable: {} {}", pk.name, pk.version));
    }
    for f in &rep.findings {
        lines.push(trf!("检测：{} {} — {}", "Finding: {} {} — {}", f.name, f.version, f.evidence));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------- 布局辅助函数

fn section_head(title: impl Into<SharedString>, note: Option<String>) -> Div {
    let mut row = div()
        .flex()
        .items_baseline()
        .flex_wrap()
        .gap_2()
        .child(div().flex_shrink_0().whitespace_nowrap().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(text())).child(title.into()));
    if let Some(n) = note {
        row = row.child(div().min_w_0().text_size(px(11.5)).text_color(rgb(tertiary())).child(n));
    }
    row
}

fn card() -> Div {
    div().w_full().min_w_0().flex().flex_col().gap_2().p(px(12.)).rounded(px(8.)).bg(rgb(panel())).border_1().border_color(rgb(border()))
}

fn pill(label: impl Into<SharedString>, fg: u32, bg: u32) -> Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(rgba(bg))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(fg))
        .child(label.into())
}

fn kv_row(key: impl Into<SharedString>, val: impl Into<SharedString>, warn: bool) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .gap_3()
        .py(px(3.))
        .border_b_1()
        .border_color(rgba(hover()))
        .child(div().w(px(132.)).flex_shrink_0().whitespace_nowrap().text_size(px(11.5)).text_color(rgb(tertiary())).child(key.into()))
        .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(if warn { warning() } else { text() })).child(val.into()))
}

fn hex_preview(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() * 3);
    for (i, &x) in b.iter().enumerate() {
        use std::fmt::Write as _;
        if i > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{x:02X}");
    }
    out
}

// ---------------------------------------------------------------------- 视图渲染

/// 渲染 PE 检测主页面（左侧主检视卡片 + 右侧可折叠 Studio 元数据面板）。
pub fn view(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let Some(v) = &p.pe else { return div().into_any_element() };

    let rep = match v.report.as_ref() {
        Ok(r) => r,
        Err(e) => {
            return div().size_full().p_4().text_color(rgb(danger())).child(trf!("无法解析 PE 结构：{e}", "Cannot parse PE structure: {e}")).into_any_element();
        }
    };

    let mut page = crate::scrollbar::area_with("pe-page", &v.scroll)
        .size_full()
        .p(px(14.))
        .pr(px(crate::scrollbar::GUTTER + 6.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let Some(p) = &this.preview else { return };
                let ctx = super::menu_ctx(p);
                let summary = p.pe.as_ref().and_then(|pv| pv.report.as_ref().as_ref().ok()).map(summary_text);
                let model = crate::menu::registry::build_preview_pe_menu(&ctx, this.mode == super::Mode::Hex, summary);
                this.open_context_menu("pe-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
            }),
        );

    // ------------------------------------------------------------------ 1. 加壳与保护检测卡片
    let mut pack_card = card();
    let (status_label, status_fg, status_bg) = if rep.unpackable.is_some() {
        (tr!("支持静态脱壳", "Statically Unpackable"), accent_text(), 0x0A84_FF26)
    } else if rep.findings.iter().any(|f| f.level == PackerLevel::DetectedUnsupported) {
        (tr!("检出已知壳 / 保护", "Packer / Protection Detected"), warning(), 0xFFD6_0A24)
    } else if !rep.findings.is_empty() {
        (tr!("含封装 / 运行时特征", "Wrapper / Runtime Notice"), accent_text(), 0x0A84_FF1F)
    } else {
        (tr!("未检出已知加壳特征", "No Known Packer Signature"), success(), 0x30D1_5824)
    };

    let mut pack_top = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(text()))
                .child(tr!("加壳与保护检测", "Packer & Protection Detection")),
        )
        .child(pill(status_label, status_fg, status_bg));

    if let Some(crack) = &rep.sibling_crack {
        let cname = crack.file_name().map_or_else(|| crack.display().to_string(), |n| n.to_string_lossy().into_owned());
        pack_top = pack_top.child(pill(trf!("已有解壳副本：{cname}", "Unpacked copy: {cname}"), success(), 0x30D1_5820));
    }
    pack_card = pack_card.child(pack_top);

    if rep.findings.is_empty() {
        pack_card = pack_card.child(div().text_size(px(12.)).text_color(rgb(secondary())).child(tr!(
            "严格按真实节表、入口桩与数据目录特征核查，未匹配到已知保护壳签名。",
            "Checked strictly against section, entry-stub, and directory signatures; no known packer matched."
        )));
    } else {
        for f in &rep.findings {
            let (tag_txt, fg, bg) = match f.level {
                PackerLevel::Supported => (tr!("可脱壳", "Unpackable"), accent_text(), 0x0A84_FF26),
                PackerLevel::DetectedUnsupported => (tr!("仅识别", "Detected"), warning(), 0xFFD6_0A24),
                PackerLevel::Notice => (tr!("提示", "Notice"), secondary(), hover()),
            };
            let title = if f.version.is_empty() { f.name.clone() } else { format!("{} {}", f.name, f.version) };
            pack_card = pack_card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(rgba(card_bg()))
                    .border_1()
                    .border_color(rgb(border()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(pill(tag_txt, fg, bg))
                            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(text())).child(title)),
                    )
                    .child(div().min_w_0().text_size(px(11.5)).text_color(rgb(secondary())).child(f.evidence.clone())),
            );
        }
    }

    if !rep.high_entropy_sections.is_empty() {
        pack_card = pack_card.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .px(px(8.))
                .py(px(5.))
                .rounded(px(5.))
                .bg(rgba(0xFFD6_0A18))
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(warning()))
                        .child(tr!("高熵节 (>=7.20)：", "High-entropy sections (>=7.20):")),
                )
                .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(text())).child(rep.high_entropy_sections.join(", "))),
        );
    }

    // 一键脱壳按钮条（当识别出受支持的壳且关联磁盘路径时显示）
    if let (Some(packer), Some(exe_path)) = (&rep.unpackable, &rep.path) {
        let out_default = vnab_core::unpack::default_output_path(exe_path);
        let out_name = out_default.file_name().map_or_else(|| out_default.display().to_string(), |s| s.to_string_lossy().into_owned());
        let exists = out_default.exists();
        let p_def = exe_path.clone();
        let name_def = packer.name.clone();
        let p_save = exe_path.clone();
        let name_save = packer.name.clone();

        let btn_default = div()
            .id("pe-unpack-default")
            .flex_shrink_0()
            .whitespace_nowrap()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(5.))
            .bg(rgb(if exists { control() } else { accent() }))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if exists { secondary() } else { on_accent() }))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(if exists { control_hover() } else { accent_hover() })))
            .child(if exists {
                trf!("目标已存在（{out_name}）", "Target exists ({out_name})")
            } else {
                trf!("静态脱壳 → {out_name}", "Static Unpack → {out_name}")
            })
            .tooltip(tip(if exists {
                trf!(
                    "同目录已存在 {out_name}（不会覆盖）；请使用右侧“脱壳另存为…”保存到新路径",
                    "{out_name} already exists (no overwrite); use 'Unpack Save As…' to pick another path"
                )
            } else {
                tr!(
                    "纯静态脱壳并输出到同目录（不运行原程序、不覆盖原文件），脱壳过程会实时输出到控制台",
                    "Pure static unpack to the same folder (never runs or overwrites original); live progress streams to Console"
                )
                .to_owned()
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings.console = true;
                this.unpack_exe(p_def.clone(), None, name_def.clone(), cx);
            }));

        let btn_save_as = div()
            .id("pe-unpack-save-as")
            .flex_shrink_0()
            .whitespace_nowrap()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(5.))
            .bg(rgb(control()))
            .border_1()
            .border_color(rgb(border()))
            .text_size(px(12.))
            .text_color(rgb(text()))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(control_hover())))
            .child(tr!("脱壳另存为…", "Unpack Save As…"))
            .tooltip(tip(tr!("选择目标路径保存脱壳后的新 .exe（不覆盖已有文件）", "Choose a target path to save the unpacked .exe (never overwrites)")))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings.console = true;
                this.unpack_exe_save_as(p_save.clone(), name_save.clone(), cx);
            }));

        let work_dst: Option<std::path::PathBuf> = this.preview.as_ref().and_then(|p| p.game.as_ref()).and_then(|g| {
            let rel = exe_path.strip_prefix(g.root()).ok()?;
            Some(vnab_core::workplace::ARCHIVE_OUT.under(&g.work()).join(rel))
        });
        let mut btn_row = div().flex().items_center().flex_wrap().gap_2().pt(px(2.)).child(btn_default).child(btn_save_as);
        if let Some(wdst) = work_dst {
            let p_work = exe_path.clone();
            let name_work = packer.name.clone();
            let w_exists = wdst.exists();
            let w_tip = if w_exists {
                trf!("工作目录已存在 {}（不覆盖）", "Already exists in work folder: {} (no overwrite)", wdst.display())
            } else {
                trf!("静态脱壳并输出到工作目录 {}", "Static unpack to work folder {}", wdst.display())
            };
            btn_row = btn_row.child(
                div()
                    .id("pe-unpack-work")
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .bg(rgb(control()))
                    .border_1()
                    .border_color(rgb(border()))
                    .text_size(px(12.))
                    .text_color(rgb(if w_exists { secondary() } else { text() }))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(control_hover())))
                    .child(tr!("脱壳到工作目录", "Unpack to Work Folder"))
                    .tooltip(tip(w_tip))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.console = true;
                        this.unpack_exe(p_work.clone(), Some(wdst.clone()), name_work.clone(), cx);
                    })),
            );
        }
        pack_card = pack_card.child(btn_row);
    }
    page = page.child(pack_card);

    // ------------------------------------------------------------------ 2. PE 基础信息卡片
    let mut basic_card = card();
    basic_card =
        basic_card.child(section_head(tr!("PE 基础信息", "PE Basic Info"), Some(format!("{} · {} · {}", rep.arch, rep.file_kind, size(rep.file_size)))));
    basic_card = basic_card
        .child(kv_row(tr!("架构 / 类型", "Arch / Kind"), format!("{} · {} (Machine 0x{:04X})", rep.arch, rep.file_kind, rep.machine), false))
        .child(kv_row(tr!("子系统", "Subsystem"), format!("{} ({})", rep.subsystem_name, rep.subsystem), false))
        .child(kv_row(
            tr!("入口点 (EP)", "Entry point"),
            format!(
                "RVA 0x{:08X}  ·  VA 0x{:X}  ·  {}{}",
                rep.entry_point,
                rep.image_base.wrapping_add(u64::from(rep.entry_point)),
                rep.ep_section.as_deref().unwrap_or("?"),
                if rep.ep_bytes.is_empty() { String::new() } else { format!("  ·  {}", hex_preview(&rep.ep_bytes)) }
            ),
            false,
        ))
        .child(kv_row(
            tr!("映像基址 / 映像大小", "ImageBase / Size"),
            format!("0x{:X}  ·  {}  （{} {}）", rep.image_base, size(u64::from(rep.size_of_image)), tr!("头", "headers"), size(u64::from(rep.size_of_headers))),
            false,
        ))
        .child(kv_row(
            tr!("节对齐 / 文件对齐", "Section / File Align"),
            format!(
                "0x{:X} / 0x{:X}  ·  {} {}.{:02}",
                rep.section_alignment,
                rep.file_alignment,
                tr!("链接器", "Linker"),
                rep.linker_version.0,
                rep.linker_version.1
            ),
            false,
        ))
        .child(kv_row(tr!("编译时间戳", "TimeDateStamp"), format!("{}  (0x{:08X})", rep.timestamp_utc, rep.timestamp), false))
        .child(kv_row(tr!("文件整体熵", "Whole-file Entropy"), format!("{:.2} / 8.00", rep.whole_entropy), rep.whole_entropy >= 7.20));

    let (csum_str, csum_warn) = match rep.checksum_computed {
        Some(c) if rep.checksum_header == 0 => (trf!("0x00000000（头未填，实算 0x{c:08X}）", "0x00000000 (unset, computed 0x{c:08X})"), false),
        Some(c) if c == rep.checksum_header => (trf!("0x{c:08X}（校验一致）", "0x{c:08X} (verified)"), false),
        Some(c) => (trf!("头 0x{:08X} ≠ 实算 0x{c:08X}", "header 0x{:08X} != computed 0x{c:08X}", rep.checksum_header), true),
        None => (format!("0x{:08X}", rep.checksum_header), false),
    };
    basic_card = basic_card.child(kv_row(tr!("PE 校验和", "PE CheckSum"), csum_str, csum_warn));

    let sign_str = match rep.signed {
        Some((off, sz)) => trf!("已附带 Authenticode 签名（偏移 0x{off:X}，大小 {}）", "Authenticode present (offset 0x{off:X}, size {})", size(u64::from(sz))),
        None => tr!("无 Authenticode 数字签名", "No Authenticode signature").to_owned(),
    };
    basic_card = basic_card.child(kv_row(tr!("数字签名", "Signature"), sign_str, false));

    if rep.tls_callbacks > 0 {
        basic_card = basic_card.child(kv_row(
            tr!("TLS 回调", "TLS Callbacks"),
            trf!("{} 个（先于主入口点执行）", "{} callbacks (run before entry point)", rep.tls_callbacks),
            true,
        ));
    }
    if let Some(pdb) = &rep.pdb_path {
        basic_card = basic_card.child(kv_row(tr!("调试 PDB", "Debug PDB"), pdb.clone(), false));
    }

    // 安全特性标签条
    let mut flag_row = div().w_full().min_w_0().flex().items_center().flex_wrap().gap_1().pt(px(4.)).child(
        div().w(px(132.)).flex_shrink_0().whitespace_nowrap().text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("安全缓解标志", "Security flags")),
    );
    if rep.security_flags.is_empty() {
        flag_row = flag_row.child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("无", "None")));
    } else {
        for f in &rep.security_flags {
            flag_row = flag_row.child(pill(f.clone(), secondary(), hover()));
        }
    }
    basic_card = basic_card.child(flag_row);

    // 附加区 Overlay
    if let Some(ov) = &rep.overlay {
        let sig = ov.signature.as_deref().unwrap_or_else(|| tr!("无已知头特征", "No known magic"));
        basic_card = basic_card.child(kv_row(
            tr!("附加数据 (Overlay)", "Overlay"),
            format!("0x{:X} · {} · H={:.2} · {sig}  [{}]", ov.offset, size(ov.size), ov.entropy, ov.magic_hex),
            false,
        ));
    }

    // 版本信息（VersionInfo）
    if !rep.version_info.is_empty() {
        basic_card = basic_card.child(
            div()
                .pt(px(6.))
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(secondary()))
                .child(tr!("版本信息（RT_VERSION）", "Version Info (RT_VERSION)")),
        );
        for (k, val) in &rep.version_info {
            basic_card = basic_card.child(kv_row(k.clone(), val.clone(), false));
        }
    }
    page = page.child(basic_card);

    // ------------------------------------------------------------------ 3. 节表（含权限与熵条）
    let mut sec_card = card();
    sec_card = sec_card.child(section_head(tr!("PE 节表", "Sections"), Some(vnab_core::log::items(rep.sections.len(), "个节", "sections"))));
    let header_row = div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .px(px(6.))
        .py(px(4.))
        .rounded(px(4.))
        .bg(rgba(card_bg()))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(tertiary()))
        .child(div().w(px(96.)).flex_shrink_0().whitespace_nowrap().child(tr!("节名", "Name")))
        .child(div().w(px(82.)).flex_shrink_0().whitespace_nowrap().child("RVA"))
        .child(div().w(px(80.)).flex_shrink_0().whitespace_nowrap().child(tr!("虚拟大小", "VSize")))
        .child(div().w(px(80.)).flex_shrink_0().whitespace_nowrap().child(tr!("原始大小", "RawSize")))
        .child(div().w(px(44.)).flex_shrink_0().whitespace_nowrap().child(tr!("权限", "Perm")))
        .child(div().w(px(108.)).flex_shrink_0().whitespace_nowrap().child(tr!("香农熵", "Entropy")))
        .child(div().flex_1().min_w_0().whitespace_nowrap().child(tr!("标记", "Flags")));
    sec_card = sec_card.child(header_row);

    for (idx, s) in rep.sections.iter().enumerate() {
        let ent_ratio = (s.entropy / 8.0).clamp(0.0, 1.0) as f32;
        let ent_color = if s.entropy >= 7.20 && s.raw_size >= 4096 {
            danger()
        } else if s.entropy >= 6.50 {
            warning()
        } else {
            accent()
        };
        let mut tags = div().flex_1().min_w_0().flex().items_center().flex_wrap().gap_1();
        if s.has_ep {
            tags = tags.child(pill("EP", on_accent(), 0x0A84_FFCC));
        }
        if s.is_rwx {
            tags = tags.child(pill("RWX", danger(), 0xFF8A_8226));
        }
        if s.entropy >= 7.20 && s.raw_size >= 4096 {
            tags = tags.child(pill(tr!("高熵", "HighH"), warning(), 0xFFD6_0A24));
        }
        let ent_bar = div()
            .w(px(108.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div().w(px(48.)).h(px(6.)).rounded(px(3.)).bg(rgb(control())).overflow_hidden().child(div().h_full().w(relative(ent_ratio)).bg(rgb(ent_color))),
            )
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(11.))
                    .text_color(rgb(if s.entropy >= 7.20 && s.raw_size >= 4096 { warning() } else { secondary() }))
                    .child(format!("{:.2}", s.entropy)),
            );
        let row = div()
            .id(("pe-sec", idx))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px(px(6.))
            .py(px(4.))
            .border_b_1()
            .border_color(rgba(hover()))
            .text_size(px(11.5))
            .child(div().w(px(96.)).flex_shrink_0().overflow_hidden().whitespace_nowrap().font_family(MONO_FONT).text_color(rgb(text())).child(s.name.clone()))
            .child(
                div()
                    .w(px(82.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .font_family(MONO_FONT)
                    .text_color(rgb(secondary()))
                    .child(format!("0x{:08X}", s.virtual_address)),
            )
            .child(div().w(px(80.)).flex_shrink_0().whitespace_nowrap().text_color(rgb(secondary())).child(size(u64::from(s.virtual_size))))
            .child(div().w(px(80.)).flex_shrink_0().whitespace_nowrap().text_color(rgb(secondary())).child(size(u64::from(s.raw_size))))
            .child(
                div()
                    .w(px(44.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .font_family(MONO_FONT)
                    .text_color(rgb(if s.is_rwx { danger() } else { text() }))
                    .child(s.perms.clone()),
            )
            .child(ent_bar)
            .child(tags);
        sec_card = sec_card.child(row);
    }
    page = page.child(sec_card);

    // ------------------------------------------------------------------ 4. 导入表（可点击展开函数明细）
    let mut imp_card = card();
    imp_card = imp_card.child(section_head(
        tr!("导入表（Import Directory）", "Imports"),
        Some(trf!("{} 个 DLL，共 {} 个函数（点击行展开函数名）", "{} DLLs, {} functions (click a row to expand)", rep.imports.len(), rep.total_import_funcs)),
    ));
    if rep.imports.is_empty() {
        imp_card = imp_card
            .child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("导入表为空或被加壳隐藏", "No imports found (empty or hidden by packer)")));
    } else {
        for (idx, dll) in rep.imports.iter().enumerate() {
            let expanded = v.expanded_imports.contains(&idx);
            let arrow = if expanded { "▾" } else { "▸" };
            let preview: Vec<&str> = dll.funcs.iter().take(5).map(String::as_str).collect();
            let more = if dll.count > 5 { format!(", … (+{})", dll.count - 5) } else { String::new() };
            let row = div()
                .id(("pe-imp", idx))
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .px(px(6.))
                .py(px(4.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(rgba(hover())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(pv) = this.preview.as_mut().and_then(|p| p.pe.as_mut())
                        && !pv.expanded_imports.remove(&idx)
                    {
                        pv.expanded_imports.insert(idx);
                    }
                    cx.notify();
                }))
                .child(div().w(px(14.)).flex_shrink_0().text_size(px(11.)).text_color(rgb(tertiary())).child(arrow))
                .child(
                    div()
                        .w(px(160.))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .font_family(MONO_FONT)
                        .text_size(px(12.))
                        .text_color(rgb(text()))
                        .child(dll.dll_name.clone()),
                )
                .child(
                    div()
                        .w(px(64.))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .text_color(rgb(accent_text()))
                        .child(trf!("{} 项", "{}", dll.count)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .text_color(rgb(secondary()))
                        .child(format!("{}{more}", preview.join(", "))),
                );
            imp_card = imp_card.child(row);
            if expanded && !dll.funcs.is_empty() {
                let mut fn_list = div().w_full().min_w_0().pl(px(24.)).pb(px(6.)).flex().flex_wrap().gap_1();
                for fn_name in &dll.funcs {
                    fn_list = fn_list.child(pill(fn_name.clone(), secondary(), card_bg()));
                }
                if dll.count > dll.funcs.len() {
                    fn_list = fn_list.child(pill(trf!("… 另有 {} 项", "… +{} more", dll.count - dll.funcs.len()), tertiary(), hover()));
                }
                imp_card = imp_card.child(fn_list);
            }
        }
    }
    page = page.child(imp_card);

    // ------------------------------------------------------------------ 5. 导出表、EVB 虚拟文件、数据目录与资源类型
    if let Some(exp) = &rep.exports {
        let mut exp_card = card();
        exp_card = exp_card.child(section_head(
            tr!("导出表（Export Directory）", "Exports"),
            Some(format!("{} · {}", exp.dll_name, vnab_core::log::items(exp.total, "个符号", "symbols"))),
        ));
        if !exp.names.is_empty() {
            let mut tags = div().w_full().min_w_0().flex().flex_wrap().gap_1();
            for nm in &exp.names {
                tags = tags.child(pill(nm.clone(), secondary(), card_bg()));
            }
            if exp.total > exp.names.len() {
                tags = tags.child(pill(trf!("… 另有 {} 项", "… +{} more", exp.total - exp.names.len()), tertiary(), hover()));
            }
            exp_card = exp_card.child(tags);
        }
        page = page.child(exp_card);
    }

    if !rep.evb_files.is_empty() {
        let mut evb_card = card();
        evb_card = evb_card.child(section_head(
            tr!("Enigma Virtual Box 虚拟文件", "Enigma Virtual Box Virtual Files"),
            Some(vnab_core::log::items(rep.evb_files.len(), "个文件", "files")),
        ));
        for (path, orig_sz, comp) in rep.evb_files.iter().take(48) {
            evb_card =
                evb_card.child(kv_row(if *comp { tr!("压缩", "Compressed") } else { tr!("存储", "Stored") }, format!("{path}  ({})", size(*orig_sz)), false));
        }
        if rep.evb_files.len() > 48 {
            evb_card = evb_card.child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(trf!(
                "… 另有 {} 个虚拟文件",
                "… and {} more virtual files",
                rep.evb_files.len() - 48
            )));
        }
        page = page.child(evb_card);
    }

    if !rep.data_dirs.is_empty() || !rep.resource_types.is_empty() {
        let mut dir_card = card();
        dir_card = dir_card.child(section_head(
            tr!("数据目录与资源统计", "Data Directories & Resources"),
            Some(format!(
                "{} · {}",
                vnab_core::log::items(rep.data_dirs.len(), "个目录", "directories"),
                vnab_core::log::items(rep.resource_types.len(), "类资源", "resource types")
            )),
        ));
        for d in &rep.data_dirs {
            dir_card = dir_card.child(kv_row(format!("#{:02} {}", d.index, d.name), format!("RVA 0x{:08X}  ·  {}", d.rva, size(u64::from(d.size))), false));
        }
        if !rep.resource_types.is_empty() {
            let mut res_tags = div().w_full().min_w_0().flex().flex_wrap().gap_1().pt(px(4.));
            for rt in &rep.resource_types {
                res_tags = res_tags.child(pill(format!("{} ×{} ({})", rt.name, rt.count, size(rt.total_bytes)), secondary(), card_bg()));
            }
            dir_card = dir_card.child(res_tags);
        }
        page = page.child(dir_card);
    }

    // ------------------------------------------------------------------ 6. 引擎提供的内嵌文件摘要（若存在）
    if let Body::Info(lines) = &p.content.body
        && !lines.is_empty()
    {
        let mut emb_card = card();
        emb_card = emb_card.child(section_head(tr!("内嵌文件与引擎附加说明", "Embedded Files & Engine Notes"), None));
        for line in lines {
            if line.is_empty() {
                continue;
            }
            emb_card = emb_card.child(div().min_w_0().font_family(MONO_FONT).text_size(px(11.5)).text_color(rgb(secondary())).child(line.clone()));
        }
        page = page.child(emb_card);
    }

    // 右侧可折叠 Adobe Studio 元数据面板
    let dock = if this.settings.studio_dock {
        let st = crate::theme::studio();
        let width = this.settings.studio_dock_w;
        let meta = v.inspect.as_ref();
        let meta_cnt: usize = meta.map_or(0, |r| r.sections.iter().map(|s| s.rows.len()).sum());
        let mut tab = vnab_studio::DockTab::new("pe-meta", tr!("PE 元数据", "PE Metadata"));
        if meta_cnt > 0 {
            tab = tab.with_badge(meta_cnt.to_string());
        }
        let group = vnab_studio::DockGroup::new("pe-dock", vec![tab], 0, false);
        let header = vnab_studio::render_dock_group_header(&group, st, Some(super::studio::dock_hide_button(cx)), |_, _, _| {}, None);
        let body = super::studio::render_meta_panel(this, meta, &[], &p.studio.pe_dock_scroll, "pe-meta-scroll", None, cx);
        vnab_studio::render_dock_shell("pe-studio-dock", width, st)
            .relative()
            .child(header)
            .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
            .child(super::studio::dock_resize_handle(width, cx))
            .into_any_element()
    } else {
        super::studio::dock_collapsed_rail(tr!("PE 信息", "PE Info"), cx)
    };

    div().size_full().flex().flex_row().child(div().flex_1().min_w_0().h_full().flex().flex_col().child(page)).child(dock).into_any_element()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use vnab_core::browse::{Body, Content, Loc};

    use super::analyze;

    #[test]
    fn analyze_detects_in_memory_pe_and_ignores_non_pe() {
        let mut pe = vec![0u8; 0x400];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes());
        pe[0x96..0x98].copy_from_slice(&0x0102u16.to_le_bytes());
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
        pe[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sh = opt + 0xE0;
        pe[sh..sh + 8].copy_from_slice(b".text\0\0\0");
        pe[sh + 8..sh + 12].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 12..sh + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sh + 16..sh + 20].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 20..sh + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 36..sh + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());

        let loc = Loc::Path(PathBuf::from("__nonexistent_in_memory_sample__.dll"));
        let content = Content {
            key: loc.key(),
            name: "sample.dll".into(),
            bytes: Arc::new(pe),
            info: String::new(),
            notes: Vec::new(),
            body: Body::Info(Vec::new()),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        let got = analyze(&loc, None, &content).expect("valid PE must produce PeView analysis");
        let rep = got.as_ref().as_ref().expect("valid PE must parse without error");
        assert_eq!(rep.arch, "PE32 (x86)");
        assert_eq!(rep.sections.len(), 1);

        let non_pe = Content { bytes: Arc::new(b"plain binary payload".to_vec()), ..content };
        assert!(analyze(&loc, None, &non_pe).is_none());
    }
}
