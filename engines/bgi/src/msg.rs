//! BGI 翻译文本（◇◆ 双行）提取、审校与零漂移回注。
//!
//! 从 `BurikoCompiledScriptVer1.00` 字节码中用栈回溯识别：
//! - `0x140 f_PrintMessage`：旁白（`msg`）与角色对话（`name` + `msg`）
//! - `0x160 f_Select` / `0x168..0x17F` / `0x460 f_SelectLine`：直接参数及局部缓冲选项（`sel`）
//! - `0x118 f_SetSceneName` / `0x11E f_SetCaption` / `0x13F f_SetDefaultCaption`：非空非 ASCII 标题（`title`）
//!
//! 排除 `line()`、`f_NotifyOfFunctionName`、`f_NotifyOfLineCount` 与纯 ASCII 资源名。
//! 回注时经 [`crate::script::v1::patch_strings`] 仅更新目标 `push_string` 的字符串池偏移，不改动任何代码地址或跳转目标。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Result, bail, ensure};
use vnab_core::encoding::Codepage;
use vnab_kit::pairs::{self, Review};

use crate::script::opcodes::is_v1_select;
use crate::script::v1::{V1Script, V1Val, escape_for_asm, patch_strings};

/// 一条可翻译文本条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// 对应 `push_string` 指令相对代码基址的字节偏移（用于零漂移精准回注）。
    pub inst_offset: usize,
    /// 条目种类：`name` / `msg` / `sel` / `title`。
    pub kind: &'static str,
    pub text: String,
}

#[derive(Debug, Clone)]
enum StackVal {
    Str { inst_offset: usize, text: String },
    Int,
    LocalBase,
    Other,
}

fn contains_non_ascii(s: &str) -> bool {
    !s.is_ascii()
}

/// 从已解析的 v1 脚本中按执行序提取所有面向玩家的文本条目。
#[must_use]
pub fn extract(script: &V1Script) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut seen_offsets: BTreeMap<usize, ()> = BTreeMap::new();
    let mut stack: Vec<StackVal> = Vec::new();
    // 跟踪通过 `push_base_offset + push_string + move(2)` 写入局部缓冲的选项字符串（供 f_Select 使用）
    let mut pending_local_strings: Vec<(usize, String)> = Vec::new();

    let mut push_entry = |inst_offset: usize, kind: &'static str, text: String| {
        if !text.is_empty() && seen_offsets.insert(inst_offset, ()).is_none() {
            out.push(Entry { inst_offset, kind, text });
        }
    };

    for inst in &script.insts {
        if script.labels.contains(&(inst.offset as u32)) {
            stack.clear();
        }
        match inst.op {
            0x000 => {
                if !inst.args.is_empty() {
                    stack.push(StackVal::Int);
                }
            }
            0x001 => stack.push(StackVal::Other),
            0x002 => {
                if !inst.args.is_empty() {
                    stack.push(StackVal::LocalBase);
                }
            }
            0x003 => {
                if let Some(V1Val::String { text, .. }) = inst.args.first() {
                    stack.push(StackVal::Str { inst_offset: inst.offset, text: text.clone() });
                }
            }
            // `move(2)` 把栈顶写入局部地址（常见于 select 选项数组赋值）
            0x009 => {
                if let Some(StackVal::Str { inst_offset, text }) = stack.pop() {
                    let is_local = matches!(stack.last(), Some(StackVal::LocalBase));
                    let _ = stack.pop();
                    if is_local && contains_non_ascii(&text) {
                        pending_local_strings.push((inst_offset, text));
                    }
                } else {
                    let _ = stack.pop();
                }
            }
            0x008 => {
                let _ = stack.pop();
                stack.push(StackVal::Other);
            }
            // nargs(n) 仅标记下一条调用的参数个数，不清空栈
            0x03F | 0x07F => {}
            // 调试/行号/函数名通知：弹出对应参数，不提取
            0x0FB | 0x0FE | 0x0FD => {
                stack.clear();
            }
            // 消息打印调用 f_PrintMessage (0x140)
            0x140 => {
                let strs: Vec<(usize, String)> = stack
                    .iter()
                    .filter_map(|v| match v {
                        StackVal::Str { inst_offset, text } => Some((*inst_offset, text.clone())),
                        _ => None,
                    })
                    .collect();
                match strs.as_slice() {
                    [(off, text)] => {
                        push_entry(*off, "msg", text.clone());
                    }
                    [first, second] => {
                        // 常见现代 BGI 顺序为 (flags, speaker, text)；旧版偶见 (text, speaker, flags)
                        let last_is_str = matches!(stack.last(), Some(StackVal::Str { .. }));
                        if last_is_str {
                            push_entry(first.0, "name", first.1.clone());
                            push_entry(second.0, "msg", second.1.clone());
                        } else {
                            push_entry(second.0, "name", second.1.clone());
                            push_entry(first.0, "msg", first.1.clone());
                        }
                    }
                    many if !many.is_empty() => {
                        for (i, (off, text)) in many.iter().enumerate() {
                            let kind = if i + 1 == many.len() { "msg" } else { "name" };
                            push_entry(*off, kind, text.clone());
                        }
                    }
                    _ => {}
                }
                stack.clear();
                pending_local_strings.clear();
            }
            // 选择肢类调用
            op if is_v1_select(op) => {
                for (off, text) in pending_local_strings.drain(..) {
                    push_entry(off, "sel", text);
                }
                for v in &stack {
                    if let StackVal::Str { inst_offset, text } = v
                        && contains_non_ascii(text)
                    {
                        push_entry(*inst_offset, "sel", text.clone());
                    }
                }
                stack.clear();
            }
            // 窗口标题 / 场景名
            0x118 | 0x11E | 0x13F => {
                for v in &stack {
                    if let StackVal::Str { inst_offset, text } = v
                        && contains_non_ascii(text)
                    {
                        push_entry(*inst_offset, "title", text.clone());
                    }
                }
                stack.clear();
            }
            // 算术/比较/控制流等其余调用
            0x020..=0x03A => {
                if inst.op == 0x028 || inst.op == 0x03A {
                    let _ = stack.pop();
                    stack.push(StackVal::Other);
                } else {
                    let _ = stack.pop();
                    let _ = stack.pop();
                    stack.push(StackVal::Other);
                }
            }
            // 其余系统调用或跳转：清理临时调用栈（保留 pending_local_strings 仅在跳转/调用前短暂有效）
            0x015..=0x01F => {
                stack.clear();
                pending_local_strings.clear();
            }
            _ => {
                stack.clear();
            }
        }
    }
    out
}

/// 把文本行转成 ◇◆ 双行格式中的单行内容（换行写成 `\n`，保留 `<R...>` 注音）。
#[must_use]
pub fn format_one_line(text: &str) -> String {
    escape_for_asm(text).replace("\\\"", "\"")
}

/// 把 ◇◆ 双行格式中单行译文还原为 `encode_escaped` 可编码的转义形式。
#[must_use]
fn prepare_for_encode(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        if c == '"' {
            out.push_str("\\\"");
        } else {
            out.push(c);
        }
    }
    out
}

/// 将条目列表写成标准 `vnab` ◇◆ 双行翻译文件。
#[must_use]
pub fn export_text(member_label: &str, entries: &[Entry]) -> String {
    let mut out = String::with_capacity(entries.len() * 80 + 128);
    let _ = writeln!(out, "//! BGI {member_label} ({})", entries.len());
    let _ = writeln!(out, "//! ◇ 原文  ◆ 译文（请只修改 ◆ 行；换行写作 \\n，保留 <R注音>正文</R> 标记）");
    for (i, e) in entries.iter().enumerate() {
        let id = i + 1;
        let line = format_one_line(&e.text);
        let _ = writeln!(out, "◇{id:05}◇{}◇{line}", e.kind);
        let _ = writeln!(out, "◆{id:05}◆{}◆{line}", e.kind);
        out.push('\n');
    }
    out
}

/// 核查并回注一份 ◇◆ 译文到原始 v1 字节码中，返回 `(新字节码, 审校报告, 改动条数)`。
pub fn inject(original_v1: &[u8], entries: &[Entry], pairs_text: &str, write_cp: Codepage, member_label: &str) -> Result<(Vec<u8>, Review, usize)> {
    let parsed_pairs = pairs::pairs(pairs_text)?;
    ensure!(
        parsed_pairs.len() == entries.len(),
        "{}",
        trf!("{member_label}：译文条数 {} 与脚本原条数 {} 不一致", "{member_label}: {} translation entries, script has {}", parsed_pairs.len(), entries.len())
    );
    let review = Review::default();
    review.check(member_label, pairs_text);
    let mut replacements: BTreeMap<usize, String> = BTreeMap::new();
    for (idx, (p, orig)) in parsed_pairs.iter().zip(entries).enumerate() {
        let expect_id = idx + 1;
        ensure!(
            p.id == expect_id,
            "{}",
            trf!("{member_label}：第 {expect_id} 条编号应为 {expect_id}，实际是 {}", "{member_label}: entry {expect_id} has id {}", p.id)
        );
        ensure!(
            p.kind == orig.kind,
            "{}",
            trf!("{member_label}：编号 {expect_id} 种类应为 {}，实际是 {}", "{member_label}: id {expect_id} kind must be {}, got {}", orig.kind, p.kind)
        );
        let orig_line = format_one_line(&orig.text);
        // 检查 BGI 注音标签 `<R...>` 与 `</R>` 配对是否平衡
        let open_r = p.text.matches("<R").count();
        let close_r = p.text.matches("</R>").count();
        if open_r != close_r {
            bail!(
                "{}",
                trf!(
                    "{member_label} 编号 {}：<R…>（{open_r}）与 </R>（{close_r}）数量不匹配",
                    "{member_label} id {}: mismatched <R...> ({open_r}) and </R> ({close_r})",
                    p.id
                )
            );
        }
        if p.text != orig_line {
            replacements.insert(orig.inst_offset, prepare_for_encode(&p.text));
        }
    }
    let changed = replacements.len();
    let patched = if changed == 0 { original_v1.to_vec() } else { patch_strings(original_v1, &replacements, write_cp)? };
    Ok((patched, review, changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::v1::{assemble, parse};

    #[test]
    fn extract_export_and_inject_dialogue() {
        let asm = "\
#v1
#encoding cp932
\tpush_dword(1);
\tpush_dword(1);
\tpush_dword(0);
\tpush_string(\"桜雅\");
\tpush_string(\"「こんにちは」\");
\tf_PrintMessage();
\tpush_dword(1);
\tpush_dword(0);
\tpush_string(\"地の文テスト。\");
\tf_PrintMessage();
\tf_TerminateExecutionOfScript();
";
        let bin = assemble(asm, None).unwrap();
        let parsed = parse(&bin, Codepage::Cp932).unwrap();
        let entries = extract(&parsed);
        assert_eq!(entries.len(), 3);
        assert_eq!((entries[0].kind, entries[0].text.as_str()), ("name", "桜雅"));
        assert_eq!((entries[1].kind, entries[1].text.as_str()), ("msg", "「こんにちは」"));
        assert_eq!((entries[2].kind, entries[2].text.as_str()), ("msg", "地の文テスト。"));

        let txt = export_text("test", &entries).replace("◆00002◆msg◆「こんにちは」", "◆00002◆msg◆「你好世界」");
        let (patched, _review, changed) = inject(&bin, &entries, &txt, Codepage::Gbk, "test").unwrap();
        assert_eq!(changed, 1);
        let p2 = parse(&patched, Codepage::Gbk).unwrap();
        let e2 = extract(&p2);
        assert_eq!(e2[1].text, "「你好世界」");
    }
}
