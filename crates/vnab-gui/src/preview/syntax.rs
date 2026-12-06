//! 轻量按行代码与反汇编语法着色器（只改显示颜色，不改动原文字符与字节偏移）：
//!
//! 语言类别优先取文本主体携带的 [`vnab_core::browse::TextSyntax`] 提示（由各插件声明），
//! 未指定时仅按通用文件扩展名（`.js`/`.ts`/`.json`/`.ini`/`.cfg`/`.toml`/`.xml`/`.asm`）与通用注释头推断；
//! 宿主不识别任何引擎专有扩展名或引擎名。
//! 普通对话文本返回 [`SyntaxLang::None`]，避免干扰正文与内联控制符高亮。

use std::ops::Range;

use vnab_core::browse::TextSyntax;

use crate::theme;

/// 语法着色类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxKind {
    Keyword,
    String,
    Number,
    Type,
    Func,
    Comment,
}

impl SyntaxKind {
    /// 对应当前深/浅色主题的 RGB 前景色；`on_diff` 为真时提高行内注释对比度以兼容红绿差异背景。
    #[must_use]
    pub fn color(self, on_diff: bool) -> u32 {
        match self {
            Self::Keyword => theme::syn_keyword(),
            Self::String => theme::syn_string(),
            Self::Number => theme::syn_number(),
            Self::Type => theme::syn_type(),
            Self::Func => theme::syn_func(),
            Self::Comment => {
                if on_diff {
                    theme::secondary()
                } else {
                    theme::comment()
                }
            }
        }
    }
}

/// 识别到的代码 / 反汇编语言类别（通用文本类别，与具体引擎无关）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxLang {
    None,
    CStyle,
    Json,
    ValueTree,
    Config,
    Disasm,
    LineCmd,
    TagScript,
    Xml,
}

impl SyntaxLang {
    /// 根据插件提供的 [`TextSyntax`] 提示、通用文件扩展名、通用元数据头与 JSON 格式化状态确定着色模式。
    #[must_use]
    pub fn resolve(hint: TextSyntax, name: &str, lines: &[String], json_on: bool) -> Self {
        if json_on {
            return Self::Json;
        }
        match hint {
            TextSyntax::Plain => return Self::None,
            TextSyntax::CStyle => return Self::CStyle,
            TextSyntax::ValueTree => return Self::ValueTree,
            TextSyntax::Config => return Self::Config,
            TextSyntax::Disasm => return Self::Disasm,
            TextSyntax::LineCmd => return Self::LineCmd,
            TextSyntax::TagScript => return Self::TagScript,
            TextSyntax::Json => return Self::Json,
            TextSyntax::Xml => return Self::Xml,
            TextSyntax::Auto => {}
        }
        // 未提供显式提示时，仅识别通用工具头与标准通用扩展名（不硬编码引擎专有格式）。
        let mut saw_vnab_asm = false;
        let mut saw_version = false;
        let mut saw_encoding = false;
        let mut saw_format_eq = false;
        let mut checked = 0usize;
        for raw in lines {
            let t = raw.trim_start_matches('\u{FEFF}').trim();
            if t.is_empty() {
                continue;
            }
            checked += 1;
            if t.starts_with(";! vnab 脚本") || t.starts_with(";! vnab script") || t.starts_with(";! vnab 反汇编") || t.starts_with(";! vnab disassembly")
            {
                saw_vnab_asm = true;
            }
            if t.starts_with(".encoding ") {
                saw_encoding = true;
            }
            if t.starts_with(".version ") && t[9..].trim().bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                saw_version = true;
            }
            if t.starts_with("format = \"") {
                saw_format_eq = true;
            }
            if checked >= 20 {
                break;
            }
        }
        if saw_vnab_asm || (saw_version && saw_encoding) {
            return Self::Disasm;
        }
        if saw_format_eq {
            return Self::Config;
        }
        let low = name.to_ascii_lowercase();
        let ext = low.rsplit_once('.').map_or("", |(_, e)| e);
        match ext {
            "js" | "ts" | "c" | "cpp" | "h" | "java" => Self::CStyle,
            "json" => Self::Json,
            "cf" | "ini" | "cfg" | "toml" => Self::Config,
            "xml" | "svg" | "plist" | "html" | "htm" => Self::Xml,
            "asm" | "il" => Self::Disasm,
            _ => Self::None,
        }
    }

    /// 该语言模式下是否应抑制普通剧本的内联控制符（如 `[r]` / `%f;`）以免误标数组、寄存器或字典字面量。
    #[must_use]
    pub fn is_code(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// 对单行文本执行按行词法着色，返回严格递增、互不重叠的 UTF-8 字节范围与类别。
#[must_use]
pub fn highlight_line(lang: SyntaxLang, line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    if line.is_empty() {
        return Vec::new();
    }
    match lang {
        SyntaxLang::None => Vec::new(),
        SyntaxLang::CStyle => scan_cstyle(line),
        SyntaxLang::Json => scan_json(line),
        SyntaxLang::ValueTree => scan_value_tree(line),
        SyntaxLang::Config => scan_config(line),
        SyntaxLang::Disasm => scan_disasm(line, true),
        SyntaxLang::LineCmd => scan_line_cmd(line),
        SyntaxLang::TagScript => scan_tag_script(line),
        SyntaxLang::Xml => scan_xml(line),
    }
}

/// 仅对反汇编操作数片段（如脚本表格第 4 列“参数”）着色，不把首个词当成指令助记符。
#[must_use]
pub fn highlight_asm_operands(text: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    if text.is_empty() {
        return Vec::new();
    }
    scan_disasm(text, false)
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    let n = bytes.len();
    while i < n {
        if bytes[i] == b'\\' && i + 1 < n {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    n
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let n = bytes.len();
    let mut i = start;
    if bytes.get(i) == Some(&b'0') && bytes.get(i + 1).is_some_and(|&c| matches!(c, b'x' | b'X' | b'b' | b'B')) {
        i += 2;
        while i < n && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        if bytes.get(i).is_some_and(|&c| matches!(c, b'f' | b'd')) {
            i += 1;
        }
        return i;
    }
    while i < n && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        while i < n && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if bytes.get(i).is_some_and(|&c| matches!(c, b'e' | b'E')) {
        let mut j = i + 1;
        if bytes.get(j).is_some_and(|&c| matches!(c, b'+' | b'-')) {
            j += 1;
        }
        if bytes.get(j).is_some_and(u8::is_ascii_digit) {
            i = j + 1;
            while i < n && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    // 带类型后缀的数值（如 `0i1`、`1.5f`、`2.0d`）。
    if bytes.get(i) == Some(&b'i') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 2;
        while i < n && bytes[i].is_ascii_digit() {
            i += 1;
        }
    } else if bytes.get(i).is_some_and(|&c| matches!(c, b'f' | b'd')) && !bytes.get(i + 1).is_some_and(|&c| is_ident_cont(c)) {
        i += 1;
    }
    i
}

fn is_cstyle_keyword(w: &str) -> bool {
    matches!(
        w,
        "var"
            | "const"
            | "function"
            | "class"
            | "extends"
            | "property"
            | "getter"
            | "setter"
            | "if"
            | "else"
            | "for"
            | "while"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "break"
            | "continue"
            | "return"
            | "try"
            | "catch"
            | "throw"
            | "with"
            | "new"
            | "delete"
            | "invalidate"
            | "isvalid"
            | "typeof"
            | "instanceof"
            | "incontextof"
            | "int"
            | "real"
            | "string"
            | "octet"
            | "void"
            | "null"
            | "true"
            | "false"
            | "this"
            | "super"
            | "global"
            | "static"
            | "public"
            | "private"
            | "protected"
            | "debugger"
            | "in"
    )
}

fn is_cstyle_builtin(w: &str) -> bool {
    matches!(
        w,
        "System"
            | "Storages"
            | "Plugins"
            | "Scripts"
            | "Debug"
            | "Window"
            | "Layer"
            | "Exception"
            | "AsyncTrigger"
            | "Dictionary"
            | "Array"
            | "Date"
            | "Math"
            | "RegExp"
            | "Rect"
            | "Bitmap"
            | "Font"
            | "WaveSoundBuffer"
            | "VideoOverlay"
            | "MenuItem"
            | "Timer"
            | "Pad"
            | "Clipboard"
    )
}

fn scan_cstyle(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut after_decl = false;
    while i < n {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push((i..n, SyntaxKind::Comment));
            break;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut j = i + 2;
            while j + 1 < n && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                j += 1;
            }
            let end = if j + 1 < n { j + 2 } else { n };
            out.push((i..end, SyntaxKind::Comment));
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            out.push((i..end, SyntaxKind::String));
            i = end;
            after_decl = false;
            continue;
        }
        if b == b'@' && bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
            let mut j = i + 2;
            while j < n && is_ident_cont(bytes[j]) {
                j += 1;
            }
            out.push((i..j, SyntaxKind::Keyword));
            i = j;
            after_decl = false;
            continue;
        }
        if b.is_ascii_digit() && (i == 0 || !is_ident_cont(bytes[i - 1])) {
            let end = scan_number(bytes, i);
            out.push((i..end, SyntaxKind::Number));
            i = end;
            after_decl = false;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < n && is_ident_cont(bytes[j]) {
                j += 1;
            }
            let word = &line[i..j];
            if is_cstyle_keyword(word) {
                out.push((i..j, SyntaxKind::Keyword));
                after_decl = matches!(word, "function" | "class" | "property");
            } else if after_decl {
                out.push((i..j, SyntaxKind::Func));
                after_decl = false;
            } else if is_cstyle_builtin(word) {
                out.push((i..j, SyntaxKind::Type));
            } else {
                let mut k = j;
                while k < n && bytes[k] == b' ' {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'(') {
                    out.push((i..j, SyntaxKind::Func));
                }
            }
            i = j;
            continue;
        }
        if !b.is_ascii_whitespace() {
            after_decl = false;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn scan_json(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            let mut k = end;
            while k < n && matches!(bytes[k], b' ' | b'\t') {
                k += 1;
            }
            let kind = if bytes.get(k) == Some(&b':') { SyntaxKind::Type } else { SyntaxKind::String };
            out.push((i..end, kind));
            i = end;
            continue;
        }
        if (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) || b.is_ascii_digit() {
            let start = i;
            let num_start = if b == b'-' { i + 1 } else { i };
            let end = scan_number(bytes, num_start);
            out.push((start..end, SyntaxKind::Number));
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < n && is_ident_cont(bytes[j]) {
                j += 1;
            }
            if matches!(&line[i..j], "true" | "false" | "null") {
                out.push((i..j, SyntaxKind::Keyword));
            }
            i = j;
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// 结构化键值 / 资源树文本：支持裸键名 `key:`、引号键名、
/// `void` / `null` / `true` / `false`、`res(n)` / `extra(n)` / `array[...]` 与带后缀数值。
fn scan_value_tree(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push((i..n, SyntaxKind::Comment));
            break;
        }
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            let mut k = end;
            while k < n && matches!(bytes[k], b' ' | b'\t') {
                k += 1;
            }
            let kind = if bytes.get(k) == Some(&b':') { SyntaxKind::Type } else { SyntaxKind::String };
            out.push((i..end, kind));
            i = end;
            continue;
        }
        if (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) || (b.is_ascii_digit() && (i == 0 || !is_ident_cont(bytes[i - 1]))) {
            let start = i;
            let num_start = if b == b'-' { i + 1 } else { i };
            let end = scan_number(bytes, num_start);
            out.push((start..end, SyntaxKind::Number));
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < n && (is_ident_cont(bytes[j]) || bytes[j] == b'-') {
                j += 1;
            }
            let word = &line[i..j];
            let mut k = j;
            while k < n && matches!(bytes[k], b' ' | b'\t') {
                k += 1;
            }
            if bytes.get(k) == Some(&b':') {
                out.push((i..j, SyntaxKind::Type));
            } else if matches!(word, "void" | "null" | "true" | "false" | "NaN" | "Infinity") {
                out.push((i..j, SyntaxKind::Keyword));
            } else if matches!(word, "res" | "extra" | "array") && bytes.get(k).is_some_and(|&c| matches!(c, b'(' | b'[')) {
                out.push((i..j, SyntaxKind::Func));
            }
            i = j;
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn scan_config(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let lead = bytes.iter().take_while(|&&b| matches!(b, b' ' | b'\t')).count();
    if lead >= n {
        return out;
    }
    if bytes[lead] == b'[' {
        let end = bytes[lead..].iter().position(|&b| b == b'#').map_or(n, |p| lead + p);
        let trim_end = line[..end].trim_end().len();
        if trim_end > lead {
            out.push((lead..trim_end, SyntaxKind::Keyword));
        }
        if end < n {
            out.push((end..n, SyntaxKind::Comment));
        }
        return out;
    }
    let mut eq = None;
    let mut i = lead;
    while i < n {
        if bytes[i] == b'=' {
            eq = Some(i);
            break;
        }
        if matches!(bytes[i], b'"' | b'\'' | b'#' | b';') {
            break;
        }
        i += 1;
    }
    let start_val = if let Some(pos) = eq {
        let key_end = line[..pos].trim_end().len();
        if key_end > lead {
            out.push((lead..key_end, SyntaxKind::Type));
        }
        pos + 1
    } else {
        lead
    };
    let mut i = start_val;
    while i < n {
        let b = bytes[i];
        if b == b'#' || b == b';' || (b == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            out.push((i..n, SyntaxKind::Comment));
            break;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            out.push((i..end, SyntaxKind::String));
            i = end;
            continue;
        }
        if (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) || (b.is_ascii_digit() && (i == 0 || !is_ident_cont(bytes[i - 1]))) {
            let num_start = if b == b'-' { i + 1 } else { i };
            let end = scan_number(bytes, num_start);
            out.push((i..end, SyntaxKind::Number));
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < n && is_ident_cont(bytes[j]) {
                j += 1;
            }
            if matches!(&line[i..j], "true" | "false" | "yes" | "no" | "on" | "off" | "null") {
                out.push((i..j, SyntaxKind::Keyword));
            }
            i = j;
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn is_control_opcode(w: &str) -> bool {
    matches!(
        w,
        "jmp"
            | "jf"
            | "jnf"
            | "je"
            | "jne"
            | "jz"
            | "jnz"
            | "jl"
            | "jle"
            | "jg"
            | "jge"
            | "jump"
            | "ret"
            | "return"
            | "entry"
            | "extry"
            | "throw"
            | "call"
            | "calld"
            | "calli"
            | "IF"
            | "ELSE"
            | "IFBLEND"
            | "LOOP"
            | "GOTO"
            | "GOSUB"
            | "RETURN"
            | "RETURNCODE"
            | "EXIT"
            | "END"
            | "LABEL"
            | "toplevel"
            | "function"
            | "expr"
            | "property"
            | "setter"
            | "getter"
            | "class"
            | "super"
    )
}

/// 通用字节码 / 脚本反汇编词法着色器。
fn scan_disasm(line: &str, expect_leading_op: bool) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = bytes.iter().take_while(|&&b| matches!(b, b' ' | b'\t')).count();
    if i >= n {
        return out;
    }

    let mut expect_op = expect_leading_op;

    if expect_leading_op {
        // 1. 整行标签定义：`L00000:`、`entry:`、`fn_0010:`、`S0:`、`0:`、`lbl_a, lbl_b:`。
        let rest_trim = line[i..].trim_end();
        if rest_trim.ends_with(':')
            && !rest_trim.contains('"')
            && !rest_trim.contains(';')
            && rest_trim[..rest_trim.len() - 1].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b',' | b' '))
        {
            out.push((i..i + rest_trim.len(), SyntaxKind::Type));
            return out;
        }
        // 2. 独立 `$label` 标签行。
        if bytes[i] == b'$' && rest_trim.len() > 1 && rest_trim[1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            out.push((i..i + rest_trim.len(), SyntaxKind::Type));
            return out;
        }
        // 3. `LABEL <name>` 标签定义行。
        if line[i..].starts_with("LABEL ") {
            out.push((i..i + 5, SyntaxKind::Keyword));
            let mut k = i + 6;
            while k < n && bytes[k] == b' ' {
                k += 1;
            }
            let name_end = bytes[k..].iter().position(|&b| matches!(b, b' ' | b'\t' | b';')).map_or(n, |p| k + p);
            if name_end > k {
                out.push((k..name_end, SyntaxKind::Type));
            }
            i = name_end;
            expect_op = false;
        }
        // 4. 源行号或 6 位大写十六进制 PC 前缀（后接 >=2 个空格）：
        //    如 `    3  GOSUB ...`、`    12  call ...`、`  000000  jmp ...`。
        else if bytes[i].is_ascii_hexdigit() {
            let mut j = i;
            let mut all_dec = true;
            while j < n && bytes[j].is_ascii_hexdigit() {
                if !bytes[j].is_ascii_digit() {
                    all_dec = false;
                }
                j += 1;
            }
            let len = j - i;
            let has_sep = bytes.get(j..j + 2) == Some(b"  ") || bytes.get(j) == Some(&b'\t');
            // 源行号为纯十进制，或 PC 为恰好 6 位大写十六进制（排除 `52(...)` 立即调用）。
            let is_prefix = has_sep && (all_dec || (len == 6 && bytes[i..j].iter().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b))));
            if is_prefix {
                out.push((i..j, SyntaxKind::Comment));
                i = j;
                while i < n && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
            }
        }
        // 5. 数字命令调用 `52("...", ...)` 或带偏移台词 `&27431"「……」"`。
        if expect_op && i < n && bytes[i] == b'&' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let mut j = i + 1;
            while j < n && bytes[j].is_ascii_digit() {
                j += 1;
            }
            out.push((i..j, SyntaxKind::Number));
            i = j;
            expect_op = false;
        } else if expect_op && i < n && bytes[i].is_ascii_digit() {
            let mut j = i;
            while j < n && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'(') {
                out.push((i..j, SyntaxKind::Func));
                i = j;
                expect_op = false;
            }
        }
    }

    while i < n {
        let b = bytes[i];
        // 行内注释：`//`、`#!` 或后跟空白/`!` 的 `;`（避免误把语句末尾 `ret();` 的分号标为注释）。
        if (b == b'/' && bytes.get(i + 1) == Some(&b'/'))
            || (b == b'#' && bytes.get(i + 1) == Some(&b'!'))
            || (b == b';' && bytes.get(i + 1).is_some_and(|&c| matches!(c, b' ' | b'\t' | b'!' | b';')))
        {
            out.push((i..n, SyntaxKind::Comment));
            break;
        }
        // 字符串与反引号表达式。
        if b == b'"' || b == b'\'' || b == b'`' {
            let end = scan_quoted(bytes, i, b);
            out.push((i..end, SyntaxKind::String));
            i = end;
            expect_op = false;
            continue;
        }
        // 点号 / 井号头指令（`.version` / `.encoding` / `.header` / `.property` / `#export` 等）。
        if (b == b'.' || b == b'#') && bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic) && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t')) {
            let mut j = i + 2;
            while j < n && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-')) {
                j += 1;
            }
            out.push((i..j, SyntaxKind::Keyword));
            i = j;
            expect_op = false;
            continue;
        }
        // 寄存器 `%0` / `%-1`。
        if b == b'%' && bytes.get(i + 1).is_some_and(|&c| c == b'-' || c.is_ascii_digit()) {
            let mut j = i + 1;
            if bytes.get(j) == Some(&b'-') {
                j += 1;
            }
            while j < n && bytes[j].is_ascii_digit() {
                j += 1;
            }
            out.push((i..j, SyntaxKind::Keyword));
            i = j;
            expect_op = false;
            continue;
        }
        // `@目标` / `@@偏移` / `@对象` / `@变量`。
        if b == b'@' && bytes.get(i + 1).is_some_and(|&c| c == b'@' || c == b'-' || c.is_ascii_alphanumeric() || c == b'_') {
            let mut j = i + 1;
            if bytes.get(j) == Some(&b'@') {
                j += 1;
            }
            let val_start = j;
            if bytes.get(j) == Some(&b'-') {
                j += 1;
            }
            while j < n && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'.')) {
                j += 1;
            }
            let is_hex_or_num = bytes.get(val_start).is_some_and(|&c| c.is_ascii_digit() || c == b'-');
            out.push((i..j, if is_hex_or_num { SyntaxKind::Number } else { SyntaxKind::Type }));
            i = j;
            expect_op = false;
            continue;
        }
        // `#idx` / `#:s=`（匿名参数或资源编号）。
        if b == b'#' && bytes.get(i + 1).is_some_and(|&c| c.is_ascii_digit() || c == b':') {
            let mut j = i + 1;
            while j < n && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b':' | b'_')) {
                j += 1;
            }
            let kind = if bytes.get(j) == Some(&b'=') { SyntaxKind::Type } else { SyntaxKind::Number };
            out.push((i..j, kind));
            i = j;
            expect_op = false;
            continue;
        }
        // 数字字面量（含 `0x...`、负数、浮点）。
        if (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) && (i == 0 || !is_ident_cont(bytes[i - 1])))
            || (b.is_ascii_digit() && (i == 0 || !is_ident_cont(bytes[i - 1])))
        {
            let start = i;
            let num_start = if b == b'-' { i + 1 } else { i };
            let end = scan_number(bytes, num_start);
            out.push((start..end, SyntaxKind::Number));
            i = end;
            expect_op = false;
            continue;
        }
        // 标识符：指令助记符、`WORD|`、`key=` 参数名、跳转标签 `L12` / `S0`、变量 `v0`/`t0`/`$var`。
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < n && (is_ident_cont(bytes[j]) || (bytes[j] == b':' && bytes.get(j + 1).is_some_and(u8::is_ascii_alphanumeric))) {
                j += 1;
            }
            let word = &line[i..j];
            // 文本指令 `WORD| 文本`：只高亮 `WORD|`，台词正文保持纯净默认文本色。
            if expect_op && word == "WORD" && bytes.get(j) == Some(&b'|') {
                out.push((i..j + 1, SyntaxKind::Keyword));
                break;
            }
            // 标签定义 `name:`（行中出现，如局部标签）。
            if expect_op && bytes.get(j) == Some(&b':') {
                out.push((i..j + 1, SyntaxKind::Type));
                i = j + 1;
                expect_op = false;
                continue;
            }
            if expect_op {
                let kind = if is_control_opcode(word) { SyntaxKind::Keyword } else { SyntaxKind::Func };
                out.push((i..j, kind));
                i = j;
                expect_op = false;
                continue;
            }
            // 命名参数 `key=` / `PINT:i=` / `cond:i=`。
            let is_assign_key = bytes.get(j) == Some(&b'=')
                || (bytes.get(j).is_some_and(|&c| matches!(c, b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^')) && bytes.get(j + 1) == Some(&b'='));
            if is_assign_key {
                out.push((i..j, SyntaxKind::Type));
            } else if b == b'$' || matches!(word, "true" | "false" | "null" | "void" | "label" | "raw" | "none") {
                out.push((i..j, SyntaxKind::Keyword));
            } else if (word.starts_with('L') || word.starts_with('S')) && word.len() >= 2 && word[1..].bytes().all(|c| c.is_ascii_hexdigit()) {
                out.push((i..j, SyntaxKind::Type));
            } else if bytes.get(j) == Some(&b'(') {
                out.push((i..j, SyntaxKind::Func));
            }
            i = j;
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// 行首命令 + 原文混合脚本：突出助记符（`cmd`/`name`/`msg`/`input`/`page`/`file`/`line`/`raw`），
/// `msg` 与 `name` 后面的台词 / 人名保持原文本色，避免干扰阅读。
fn scan_line_cmd(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let lead = bytes.iter().take_while(|&&b| matches!(b, b' ' | b'\t')).count();
    if lead >= n {
        return Vec::new();
    }
    if bytes[lead] == b'.' {
        return scan_disasm(line, true);
    }
    let mut end = lead;
    while end < n && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    if end == lead {
        return Vec::new();
    }
    let mnem = &line[lead..end];
    match mnem {
        "msg" => vec![(lead..end, SyntaxKind::Func)],
        "name" => vec![(lead..end, SyntaxKind::Type)],
        "input" | "page" => vec![(lead..end, SyntaxKind::Keyword)],
        "cmd" | "file" | "line" | "raw" => {
            let mut out = vec![(lead..end, SyntaxKind::Keyword)];
            let mut k = end;
            while k < n && matches!(bytes[k], b' ' | b'\t') {
                k += 1;
            }
            if k < n {
                for (r, kind) in scan_disasm(&line[k..], mnem == "cmd") {
                    out.push((r.start + k..r.end + k, kind));
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// 标签脚本：`@tag`、`*label`、`key=val`、引号串、数字与 `;` 注释。
fn scan_tag_script(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = bytes.iter().take_while(|&&b| matches!(b, b' ' | b'\t')).count();
    if i >= n {
        return out;
    }
    if bytes[i] == b'*' {
        let end = bytes[i..].iter().position(|&b| matches!(b, b' ' | b'\t' | b';')).map_or(n, |p| i + p);
        out.push((i..end, SyntaxKind::Func));
        i = end;
    } else if bytes[i] == b'@' {
        let mut j = i + 1;
        while j < n && is_ident_cont(bytes[j]) {
            j += 1;
        }
        out.push((i..j, SyntaxKind::Keyword));
        i = j;
    }
    while i < n {
        let b = bytes[i];
        if b == b';' {
            out.push((i..n, SyntaxKind::Comment));
            break;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            out.push((i..end, SyntaxKind::String));
            i = end;
            continue;
        }
        if b == b'*' && bytes.get(i + 1).is_some_and(|&c| is_ident_cont(c)) {
            let mut j = i + 2;
            while j < n && is_ident_cont(bytes[j]) {
                j += 1;
            }
            out.push((i..j, SyntaxKind::Func));
            i = j;
            continue;
        }
        if (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) || (b.is_ascii_digit() && (i == 0 || !is_ident_cont(bytes[i - 1]))) {
            let start = i;
            let num_start = if b == b'-' { i + 1 } else { i };
            let end = scan_number(bytes, num_start);
            out.push((start..end, SyntaxKind::Number));
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let mut j = i + 1;
            while j < n && is_ident_cont(bytes[j]) {
                j += 1;
            }
            if bytes.get(j) == Some(&b'=') {
                out.push((i..j, SyntaxKind::Type));
            }
            i = j;
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn scan_xml(line: &str) -> Vec<(Range<usize>, SyntaxKind)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        if bytes[i] == b'<' {
            if line[i..].starts_with("<!--") {
                let end = line[i + 4..].find("-->").map_or(n, |p| i + 4 + p + 3);
                out.push((i..end, SyntaxKind::Comment));
                i = end;
                continue;
            }
            let mut j = i + 1;
            if j < n && matches!(bytes[j], b'/' | b'?' | b'!') {
                j += 1;
            }
            let name_start = j;
            while j < n && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-' | b':' | b'.')) {
                j += 1;
            }
            if j > name_start {
                out.push((i..j, SyntaxKind::Keyword));
            }
            i = j;
            while i < n && bytes[i] != b'>' {
                let b = bytes[i];
                if b == b'"' || b == b'\'' {
                    let end = scan_quoted(bytes, i, b);
                    out.push((i..end, SyntaxKind::String));
                    i = end;
                    continue;
                }
                if is_ident_start(b) {
                    let mut k = i + 1;
                    while k < n && (bytes[k].is_ascii_alphanumeric() || matches!(bytes[k], b'_' | b'-' | b':')) {
                        k += 1;
                    }
                    if bytes.get(k) == Some(&b'=') {
                        out.push((i..k, SyntaxKind::Type));
                    }
                    i = k;
                    continue;
                }
                i += line[i..].chars().next().map_or(1, char::len_utf8);
            }
            if i < n && bytes[i] == b'>' {
                out.push((i..i + 1, SyntaxKind::Keyword));
                i += 1;
            }
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_hints_and_generic_extensions() {
        assert_eq!(SyntaxLang::resolve(TextSyntax::CStyle, "script.src", &[], false), SyntaxLang::CStyle);
        assert_eq!(SyntaxLang::resolve(TextSyntax::ValueTree, "tree.txt", &[], false), SyntaxLang::ValueTree);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Disasm, "vm.bin", &[], false), SyntaxLang::Disasm);
        assert_eq!(SyntaxLang::resolve(TextSyntax::LineCmd, "scene.bin", &[], false), SyntaxLang::LineCmd);
        assert_eq!(SyntaxLang::resolve(TextSyntax::TagScript, "anim.txt", &[], false), SyntaxLang::TagScript);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Plain, "script.js", &[], false), SyntaxLang::None);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Plain, "any.txt", &[], true), SyntaxLang::Json);

        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "optiondesc.json", &[], false), SyntaxLang::Json);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "embedded.cf", &[], false), SyntaxLang::Config);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "app.js", &[], false), SyntaxLang::CStyle);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "layout.xml", &[], false), SyntaxLang::Xml);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "dump.bin", &[";! vnab 反汇编：dump".to_owned()], false), SyntaxLang::Disasm);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "meta.txt", &["format = \"raw\"".to_owned()], false), SyntaxLang::Config);
        assert_eq!(SyntaxLang::resolve(TextSyntax::Auto, "script.txt", &["◇0001◇こんにちは".to_owned()], false), SyntaxLang::None);
    }

    #[test]
    fn highlights_disasm_line_cmd_and_value_tree() {
        // 末尾分号不误判为注释。
        let call_line = "\tpush_string(\"こんにちは\");";
        let sp = highlight_line(SyntaxLang::Disasm, call_line);
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Func && &call_line[r.clone()] == "push_string"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::String && &call_line[r.clone()] == "\"こんにちは\""));
        assert!(!sp.iter().any(|(_, k)| *k == SyntaxKind::Comment));

        // 6 位 PC 前缀 + 跳转指令 + `#!` 行内注释。
        let pc_line = "  000004  jmp label[2]  #! lbl_start";
        let sp = highlight_line(SyntaxLang::Disasm, pc_line);
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Keyword && &pc_line[r.clone()] == "jmp"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Comment && &pc_line[r.clone()] == "#! lbl_start"));

        // 源行号前缀 + 命名参数 + `WORD|` 保留台词原色。
        let cmd1 = "    3  GOSUB #:s=\"es.SND\", PINT:i=21, else=L12";
        let sp = highlight_line(SyntaxLang::Disasm, cmd1);
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Keyword && &cmd1[r.clone()] == "GOSUB"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Type && &cmd1[r.clone()] == "PINT:i"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::String && &cmd1[r.clone()] == "\"es.SND\""));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Type && &cmd1[r.clone()] == "L12"));

        let cmd2 = "    4  WORD| 「こんにちは 123」";
        let sp = highlight_line(SyntaxLang::Disasm, cmd2);
        assert_eq!(sp.len(), 2);
        assert_eq!(&cmd2[sp[1].0.clone()], "WORD|");
        assert_eq!(sp[1].1, SyntaxKind::Keyword);

        // 行首命令格式：`msg` 后正文保持原色。
        let lc = "    msg 「こんにちは」";
        let sp = highlight_line(SyntaxLang::LineCmd, lc);
        assert_eq!(sp, vec![(4..7, SyntaxKind::Func)]);

        // 寄存器 `%0` / `%-1` 与标签 `L20`。
        let reg = "    12  call %0, %-1, L20  ; note";
        let sp = highlight_line(SyntaxLang::Disasm, reg);
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Keyword && &reg[r.clone()] == "call"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Keyword && &reg[r.clone()] == "%0"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Type && &reg[r.clone()] == "L20"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Comment && &reg[r.clone()] == "; note"));

        // 结构化值树。
        let tree = "  layers: [res(0), void, 1.5f, \"bg\"]";
        let sp = highlight_line(SyntaxLang::ValueTree, tree);
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Type && &tree[r.clone()] == "layers"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Func && &tree[r.clone()] == "res"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Keyword && &tree[r.clone()] == "void"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::Number && &tree[r.clone()] == "1.5f"));
        assert!(sp.iter().any(|(r, k)| *k == SyntaxKind::String && &tree[r.clone()] == "\"bg\""));
    }

    #[test]
    fn highlights_cstyle_json_and_config_lines() {
        let line = "\tvar v1 = new global.AsyncTrigger(0x10, \"ok\"); // note";
        let cs = highlight_line(SyntaxLang::CStyle, line);
        assert!(cs.iter().any(|(r, k)| *k == SyntaxKind::Keyword && &line[r.clone()] == "var"));
        assert!(cs.iter().any(|(r, k)| *k == SyntaxKind::Type && &line[r.clone()] == "AsyncTrigger"));
        assert!(cs.iter().any(|(r, k)| *k == SyntaxKind::Number && &line[r.clone()] == "0x10"));
        assert!(cs.iter().any(|(r, k)| *k == SyntaxKind::String && &line[r.clone()] == "\"ok\""));
        assert!(cs.iter().any(|(_, k)| *k == SyntaxKind::Comment));

        let cf = highlight_line(SyntaxLang::Config, "steam=\"yes\"");
        assert_eq!(cf, vec![(0..5, SyntaxKind::Type), (6..11, SyntaxKind::String)]);

        let js = highlight_line(SyntaxLang::Json, "  \"enabled\": true,");
        assert_eq!(js, vec![(2..11, SyntaxKind::Type), (13..17, SyntaxKind::Keyword)]);
    }
}
