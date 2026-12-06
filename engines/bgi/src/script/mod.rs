//! BGI 脚本统一分发：
//! - `BurikoCompiledScriptVer1.00`（v1 剧本与框架脚本，完整反汇编 + 汇编 + 零漂移译文回注）
//! - `._bp`（紧凑系统虚拟机脚本，反汇编 + 屏幕尺寸提取）

pub mod bp;
pub mod opcodes;
pub mod v1;
pub mod vm;

use anyhow::{Result, bail};
use vnab_core::browse::{Row, Table, TableKind};
use vnab_core::encoding::Codepage;

/// 已识别的 BGI 脚本格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    CompiledV1,
    CompactBp,
}

impl ScriptKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CompiledV1 => "BurikoCompiledScriptVer1.00",
            Self::CompactBp => "BGI Compact VM (._bp)",
        }
    }
}

/// 检测解开 DSC/BSE 后的字节是否为 BGI 脚本。
#[must_use]
pub fn detect(data: &[u8]) -> Option<ScriptKind> {
    if v1::is_v1(data) {
        Some(ScriptKind::CompiledV1)
    } else if bp::is_bp(data) {
        Some(ScriptKind::CompactBp)
    } else {
        None
    }
}

/// 将任意已解封装的 BGI 脚本反汇编为文本行（不构建表格，适用于导出、diff 与全文搜索）。
pub fn disassemble_to_text(data: &[u8], cp: Codepage) -> Result<(ScriptKind, String)> {
    match detect(data) {
        Some(ScriptKind::CompiledV1) => {
            let parsed = v1::parse(data, cp)?;
            let text = v1::disassemble(&parsed, cp);
            Ok((ScriptKind::CompiledV1, text))
        }
        Some(ScriptKind::CompactBp) => {
            let parsed = bp::parse(data, cp)?;
            let text = bp::disassemble(&parsed, cp);
            Ok((ScriptKind::CompactBp, text))
        }
        None => bail!("{}", tr!("不是受支持的 BGI 脚本格式", "not a supported BGI script format")),
    }
}

/// 将任意已解封装的 BGI 脚本反汇编为文本行与表格视图（供 GUI 预览使用）。
pub fn disassemble_to_text_and_table(data: &[u8], cp: Codepage) -> Result<(ScriptKind, String, Table)> {
    let (kind, text) = disassemble_to_text(data, cp)?;
    let table = build_asm_table(&text);
    Ok((kind, text, table))
}

/// 将反汇编文本转为浏览器表格（指令 / 参数 / 注释三栏）。
#[must_use]
pub fn build_asm_table(text: &str) -> Table {
    let mut rows = Vec::new();
    for (line_idx, raw) in text.lines().enumerate() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let pos = (line_idx + 1).to_string();
        if t.starts_with(';') || t.starts_with("//") {
            rows.push(Row { pos, label: String::new(), op: String::new(), args: String::new(), comment: t.to_owned(), line: line_idx, cells: Vec::new() });
            continue;
        }
        if t.starts_with('#') {
            rows.push(Row { pos, label: t.to_owned(), op: String::new(), args: String::new(), comment: String::new(), line: line_idx, cells: Vec::new() });
            continue;
        }
        if t.ends_with(':') {
            rows.push(Row { pos, label: t.to_owned(), op: String::new(), args: String::new(), comment: String::new(), line: line_idx, cells: Vec::new() });
            continue;
        }
        let stmt = t.strip_suffix(';').unwrap_or(t);
        let (op, args) = match stmt.find('(') {
            Some(lp) if stmt.ends_with(')') => (stmt[..lp].trim().to_owned(), stmt[lp + 1..stmt.len() - 1].to_owned()),
            _ => (stmt.to_owned(), String::new()),
        };
        rows.push(Row { pos, label: String::new(), op, args, comment: String::new(), line: line_idx, cells: Vec::new() });
    }
    Table::new(TableKind::Script, rows)
}
