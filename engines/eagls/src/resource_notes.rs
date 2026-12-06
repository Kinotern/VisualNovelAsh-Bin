//! 为可逆脚本文本附加只读资源来源注释。

use std::borrow::Cow;

use crate::resources::{Catalog, Kind, Resolution, Status};
use crate::vm::{self, Ins, Operand};

const MARK: &str = " // @resource ";

/// 快速判定语句开头的命令令牌（`(` 之前）是否属于 8 条资源引用命令（数字号、`engine_command_*` 或 `vm::command_number` 具名别名）。
fn is_resource_command(content: &str) -> bool {
    let bytes = content.as_bytes();
    let end = bytes.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
    if end == 0 || bytes.get(end) != Some(&b'(') {
        return false;
    }
    let token = &content[..end];
    let num = if token.bytes().all(|b| b.is_ascii_digit()) { token.parse::<u32>().ok() } else { vm::command_number(token) };
    matches!(num, Some(0 | 41 | 42 | 49 | 61 | 80 | 100 | 110))
}

pub fn annotate(source: &str, catalog: &Catalog, qualified: &str) -> String {
    let clean = strip(source);
    if !clean.lines().any(|line| line.trim() == ".layout 1") {
        return clean.into_owned();
    }
    let mut output = String::with_capacity(clean.len() + clean.len() / 3);
    let mut body = false;
    for line in clean.split_inclusive('\n') {
        let newline = if line.ends_with("\r\n") {
            "\r\n"
        } else if line.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let line = line.strip_suffix(newline).unwrap_or(line);
        if !body {
            body = line.starts_with(".seed ") || line.starts_with(".tail ");
            output.push_str(line);
            output.push_str(newline);
            continue;
        }
        let (statement, joined) = line.strip_suffix(" \\").map_or((line, false), |line| (line, true));
        let content = statement.trim_start();
        let mut notes = Vec::new();
        if content.starts_with("name(") || content.starts_with("speaker(") {
            if let Ok(header) = crate::speaker::parse_named(content) {
                // 名字图条（g1 的 `,数`）用哪张图、裁哪一块是游戏 exe 里写死的，没有核实，不注。
                if let Some(voice) = &header.voice
                    && !voice.is_empty()
                    && voice != "0"
                    && voice != "NULL"
                {
                    notes.push(describe("voice", &catalog.resolve_literal(Kind::Audio, voice)));
                }
            }
        } else if !content.starts_with('\x60') && is_resource_command(content) {
            let program = vm::Program::parse(content);
            if let Some(Ins::Cmd { num, args }) = program.code.first() {
                let spec = match num {
                    0 => Some(("image", Kind::Image, 0)),
                    41 | 42 => Some(("script", Kind::Script, 1)),
                    49 => Some(("image", Kind::Image, 1)),
                    61 => Some(("movie", Kind::Movie, 1)),
                    80 => Some(("script", Kind::Script, 1)),
                    100 => Some(("audio", Kind::Audio, 0)),
                    110 => Some(("image", Kind::Image, 1)),
                    _ => None,
                };
                if let Some((label, kind, index)) = spec {
                    if let Some(operand) = args.get(index) {
                        match operand {
                            Operand::Str(name) if kind == Kind::Script && name == "0" => {
                                notes.push(format!("{label}={qualified:?}"));
                            }
                            Operand::Int(0) if kind == Kind::Script => notes.push(format!("{label}={qualified:?}")),
                            Operand::Str(name) if name.is_empty() || name == "NULL" || name == "0" => notes.push(format!("{label}=none")),
                            Operand::Str(name) => notes.push(describe(label, &catalog.resolve_literal(kind, name))),
                            Operand::Int(value) => notes.push(describe(label, &catalog.resolve_literal(kind, &value.to_string()))),
                            Operand::Var(value) => notes.push(format!("{label}=runtime({:?})", value.name)),
                            _ => notes.push(format!("{label}=runtime")),
                        }
                    } else if kind == Kind::Script && *num == 41 {
                        notes.push(format!("{label}={qualified:?}"));
                    }
                }
            }
        }
        output.push_str(statement);
        if !notes.is_empty() {
            output.push_str(MARK);
            output.push_str(&notes.join("; "));
        }
        if joined {
            output.push_str(" \\");
        }
        output.push_str(newline);
    }
    output
}

fn describe(label: &str, resolution: &Resolution) -> String {
    match resolution.status {
        Status::Unavailable => format!("{label}=unavailable({:?})", resolution.requested),
        Status::Missing => format!("{label}=missing({:?})", resolution.requested),
        Status::Ambiguous => {
            format!("{label}=ambiguous[{}]", resolution.candidates.iter().map(|resource| format!("{:?}", resource.path())).collect::<Vec<_>>().join(", "))
        }
        _ => resolution.unique().map_or_else(|| format!("{label}=unresolved({:?})", resolution.requested), |resource| format!("{label}={:?}", resource.path())),
    }
}

pub fn strip(source: &str) -> Cow<'_, str> {
    if !source.contains(MARK) {
        return Cow::Borrowed(source);
    }
    let mut output: Option<String> = None;
    let mut pos = 0usize;
    for raw_line in source.split_inclusive('\n') {
        let newline = if raw_line.ends_with("\r\n") {
            "\r\n"
        } else if raw_line.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let line = raw_line.strip_suffix(newline).unwrap_or(raw_line);
        let mut annotation = None;
        if !line.trim_start().starts_with([';', '/', '~', '$', '&', '\x60']) && line.contains(MARK) {
            let mut quote = None;
            let mut escaped = false;
            for (index, ch) in line.char_indices() {
                if let Some(end) = quote {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' && end == '"' {
                        escaped = true;
                    } else if ch == end {
                        quote = None;
                    }
                } else if matches!(ch, '"' | '\'' | '\x60') {
                    quote = Some(ch);
                } else if line[index..].starts_with(MARK) {
                    annotation = Some(index);
                    break;
                }
            }
        }
        if let Some(index) = annotation {
            let out = output.get_or_insert_with(|| {
                let mut s = String::with_capacity(source.len());
                s.push_str(&source[..pos]);
                s
            });
            out.push_str(&line[..index]);
            if line.ends_with(" \\") {
                out.push_str(" \\");
            }
            out.push_str(newline);
        } else if let Some(out) = &mut output {
            out.push_str(raw_line);
        }
        pos += raw_line.len();
    }
    match output {
        Some(out) => Cow::Owned(out),
        None => Cow::Borrowed(source),
    }
}

#[cfg(test)]
#[path = "../test/resource_notes.rs"]
mod tests;
