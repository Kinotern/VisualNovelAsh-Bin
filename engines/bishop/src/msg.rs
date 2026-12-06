//! BISHOP `BSXScript 3.3` 双行翻译文本（`◇◆`）导出与保持字节码 MD5 不变的回注。
//!
//! 编号映射约定（无歧义、可精确逆推回原索引）：
//! - Table 5 说话人 `i`（`0..speakers.len()`）：编号 `i + 1`，种类 `spk`；
//! - Table 6 文本 `j`（`0..messages.len()`）：编号 `speakers.len() + 1 + j`，种类按字节码归类为
//!   `msg`（旁白）、`dlg`（对话）或 `sel`（分支选项）；
//! - 导出时按字节码执行顺序分段输出（附加 `//! ` 场景标签、说话人、语音与私有符号提示注释），
//!   尾段补齐任何未被字节码直接引用的 Table 6 条目，确保 100% 覆盖；
//! - 回注时同时兼容 `//! ` 与旧 `//` 注释（由 `vnab_kit::pairs` 解析），只修改 Table 5/6，
//!   字节码段保持零改动、MD5 100% 不变。

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Result, bail, ensure};
use vnab_kit::pairs::{self, Review};

use crate::bsx::{BsxScript, MessageKind, count_private_glyphs};

/// 将 `bsxx.dat` 导出为标准 `vnab` `◇◆` 双行翻译文本（UTF-8）。
pub fn export_bsxx(script: &BsxScript) -> Result<String> {
    let refs = script.extract_message_refs()?;
    let mut out = String::with_capacity(script.messages.len() * 96 + 1024);

    let _ = writeln!(out, "//! BISHOP BSXScript 3.3 (bsxx.dat)");
    let _ = writeln!(out, "//! code_md5={}  speakers={}  messages={}", script.code_md5(), script.speakers.len(), script.messages.len());
    let _ = writeln!(out, "//! ◇ 原文  ◆ 译文（请只修改 ◆ 行；保留 \\A \\B \\n \\b \\m \\s \\r 与 U+E000..E004 符号）");
    out.push('\n');

    // 1. Table 5 说话人表（编号 1 ..= speakers.len()）
    if !script.speakers.is_empty() {
        let _ = writeln!(out, "//! === [Speakers / Table 5] ===");
        for (i, spk) in script.speakers.iter().enumerate() {
            let id = i + 1;
            let line = encode_pair_line(spk);
            if spk.contains("\\B") || spk.contains("\\A") {
                let _ = writeln!(out, "//! 含主角名宏，请保留 \\A / \\B");
            }
            let _ = writeln!(out, "◇{id:06}◇spk◇{line}");
            let _ = writeln!(out, "◆{id:06}◆spk◆{line}");
            out.push('\n');
        }
    }

    // 2. Table 6 正文与选项（按字节码执行顺序去重输出，编号 speakers.len() + 1 + msg_id）
    let base_id = script.speakers.len() + 1;
    let mut emitted = vec![false; script.messages.len()];
    let mut last_scene = String::new();

    for r in &refs {
        if r.msg_id >= script.messages.len() || emitted[r.msg_id] {
            continue;
        }
        emitted[r.msg_id] = true;
        if r.scene_label != last_scene {
            last_scene.clone_from(&r.scene_label);
            let scene_tag = if last_scene.is_empty() { "(root)" } else { last_scene.as_str() };
            let _ = writeln!(out, "//! === [{scene_tag}] ===");
        }
        let mut ctx_parts: Vec<String> = Vec::new();
        if let Some(si) = r.speaker_id
            && let Some(name) = script.speakers.get(si)
        {
            ctx_parts.push(format!("speaker={name}"));
        }
        if !r.voices.is_empty() {
            ctx_parts.push(format!("voice={}", r.voices.join(",")));
        }
        if let Some(tgt) = &r.target_label {
            ctx_parts.push(format!("goto={tgt}"));
        }
        let text = &script.messages[r.msg_id];
        let (pua, dakuten) = count_private_glyphs(text);
        if pua > 0 {
            ctx_parts.push(format!("pua_glyphs={pua}"));
        }
        if dakuten > 0 {
            ctx_parts.push(format!("dakuten_pua={dakuten}"));
        }
        if !ctx_parts.is_empty() {
            let _ = writeln!(out, "//! {}", ctx_parts.join("  "));
        }
        let id = base_id + r.msg_id;
        let kind = r.kind.tag();
        let line = encode_pair_line(text);
        let _ = writeln!(out, "◇{id:06}◇{kind}◇{line}");
        let _ = writeln!(out, "◆{id:06}◆{kind}◆{line}");
        out.push('\n');
    }

    // 3. 补齐未被字节码直接引用的 Table 6 条目，确保全表无遗漏
    let mut any_extra = false;
    for (j, text) in script.messages.iter().enumerate() {
        if emitted[j] {
            continue;
        }
        if !any_extra {
            any_extra = true;
            let _ = writeln!(out, "//! === [Unreferenced / Table 6] ===");
        }
        let id = base_id + j;
        let line = encode_pair_line(text);
        let _ = writeln!(out, "◇{id:06}◇msg◇{line}");
        let _ = writeln!(out, "◆{id:06}◆msg◆{line}");
        out.push('\n');
    }

    Ok(out)
}

/// 将 `◇◆` 译文回注到原始 `BsxScript`，返回 `(新 bsxx.dat 字节, 审校报告, 变更条数)`。
///
/// 保持字节码段与 MD5 严格不变。
pub fn import_bsxx(script: &BsxScript, pairs_text: &str, label: &str) -> Result<(Vec<u8>, Review, usize)> {
    let parsed = pairs::pairs(pairs_text)?;
    let total_expected = script.speakers.len() + script.messages.len();
    ensure!(
        parsed.len() == total_expected,
        "{}",
        trf!(
            "{label}：译文条数 {} 与脚本总条数 {}（说话人 {} + 消息 {}）不一致",
            "{label}: {} translation entries, script expects {} ({} speakers + {} messages)",
            parsed.len(),
            total_expected,
            script.speakers.len(),
            script.messages.len()
        )
    );

    let review = Review::default();
    review.check(label, pairs_text);

    // 收集原始归类表以校验种类字段
    let refs = script.extract_message_refs()?;
    let mut msg_kinds: HashMap<usize, MessageKind> = HashMap::with_capacity(refs.len());
    for r in &refs {
        msg_kinds.entry(r.msg_id).or_insert(r.kind);
    }

    let mut new_speakers = script.speakers.clone();
    let mut new_messages = script.messages.clone();
    let spk_count = script.speakers.len();
    let mut seen_spk = vec![false; spk_count];
    let mut seen_msg = vec![false; script.messages.len()];
    let mut changed = 0usize;

    for p in &parsed {
        ensure!(
            p.id >= 1 && p.id <= total_expected,
            "{}",
            trf!("{label}：编号 {} 超出范围 1..={total_expected}", "{label}: id {} out of range 1..={total_expected}", p.id)
        );
        let decoded = decode_pair_line(&p.text);
        if p.id <= spk_count {
            let si = p.id - 1;
            ensure!(p.kind == "spk", "{}", trf!("{label}：编号 {} 种类应为 spk，实际为 {}", "{label}: id {} must have kind spk, got {}", p.id, p.kind));
            if seen_spk[si] {
                bail!("{}", trf!("{label}：说话人编号 {} 重复", "{label}: duplicate speaker id {}", p.id));
            }
            seen_spk[si] = true;
            if decoded != new_speakers[si] {
                changed += 1;
                new_speakers[si] = decoded;
            }
        } else {
            let mi = p.id - spk_count - 1;
            let expected_kind = msg_kinds.get(&mi).copied().unwrap_or(MessageKind::Narration).tag();
            ensure!(
                p.kind == expected_kind,
                "{}",
                trf!("{label}：编号 {} 种类应为 {expected_kind}，实际为 {}", "{label}: id {} must have kind {expected_kind}, got {}", p.id, p.kind)
            );
            if seen_msg[mi] {
                bail!("{}", trf!("{label}：消息编号 {} 重复", "{label}: duplicate message id {}", p.id));
            }
            seen_msg[mi] = true;
            if decoded != new_messages[mi] {
                changed += 1;
                new_messages[mi] = decoded;
            }
        }
    }

    let rebuilt = script.rebuild_strings(&new_speakers, &new_messages)?;
    Ok((rebuilt, review, changed))
}

/// 保护实际控制换行符（若有原生 CR/LF 字符则转义；BISHOP 常规文本本身已使用字面 `\n` 保持不动）。
#[must_use]
fn encode_pair_line(s: &str) -> String {
    if !s.contains('\n') && !s.contains('\r') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

#[must_use]
fn decode_pair_line(s: &str) -> String {
    s.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsx::build_synthetic_script;

    #[test]
    fn export_and_import_preserve_code_md5() {
        let raw = build_synthetic_script(&["L00_001"], &["芳乃", "\\B"], &["「おはよう\u{E000}」", "これはテスト\\n二行目"]);
        let script = BsxScript::parse(&raw).unwrap();
        let orig_md5 = script.code_md5();

        let txt = export_bsxx(&script).unwrap();
        assert!(txt.contains("//! BISHOP BSXScript 3.3"));
        assert!(txt.contains("◇000001◇spk◇芳乃"));
        assert!(txt.contains("◇000003◇dlg◇「おはよう\u{E000}」"));
        assert!(txt.contains("◇000004◇msg◇これはテスト\\n二行目"));

        let edited = txt
            .replace("◆000003◆dlg◆「おはよう\u{E000}」", "◆000003◆dlg◆「早上好\u{E000}」")
            .replace("◆000004◆msg◆これはテスト\\n二行目", "◆000004◆msg◆这是测试\\n第二行");
        let (rebuilt, _review, changed) = import_bsxx(&script, &edited, "bsxx.dat").unwrap();
        assert_eq!(changed, 2);

        let parsed2 = BsxScript::parse(&rebuilt).unwrap();
        assert_eq!(parsed2.code_md5(), orig_md5);
        assert_eq!(parsed2.messages[0], "「早上好\u{E000}」");
        assert_eq!(parsed2.messages[1], "这是测试\\n第二行");
    }
}
