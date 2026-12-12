//! Readable extraction from NVLMaker's compiled AST payloads.
//!
//! The game-owned serializer is not embedded here. The script files contain type
//! tags, references and string fields; this module only returns strings that
//! can be identified without guessing the AST node layout.

/// Root type tag: 0xFF, little-endian byte length, then an assembly-qualified name.
pub fn root_type(bytes: &[u8]) -> Option<&str> {
    if bytes.first() != Some(&0xff) {
        return None;
    }
    let len = u32::from_le_bytes(bytes.get(1..5)?.try_into().ok()?) as usize;
    if !(12..=128).contains(&len) {
        return None;
    }
    let text = std::str::from_utf8(bytes.get(5..5 + len)?).ok()?;
    text.starts_with("NVLMaker.Script").then_some(text)
}

/// UTF-8 validity alone is insufficient: binary AST files often contain valid
/// ASCII control bytes and can otherwise look like ordinary text.
pub fn plain_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    if bytes.iter().any(|&b| b == 0 || b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')) {
        return None;
    }
    Some(text)
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x3040..=0x30ff)
}

fn is_script_punctuation(c: char) -> bool {
    matches!(c, '“' | '”' | '‘' | '’' | '（' | '）' | '，' | '。' | '！' | '？' | '、' | '…' | '—' | '：' | '；' | '《' | '》')
}

fn pieces(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .split(|c: char| c == '\u{fffd}' || c.is_control())
        .filter_map(|s| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_owned())
        })
        .collect()
}

/// Extract a reader view while preserving the order in the compiled file.
/// Returns `None` for files that are not NVLMaker compiled AST data.
pub fn reader_lines(bytes: &[u8]) -> Option<Vec<String>> {
    let root = root_type(bytes)?;
    let chunks = pieces(bytes);
    let mut readable = Vec::new();
    for chunk in &chunks {
        if !chunk.chars().any(is_han) {
            continue;
        }
        let first = chunk.char_indices().find(|(_, c)| is_han(*c) || is_script_punctuation(*c)).map(|(at, _)| at)?;
        let last = chunk.char_indices().rfind(|(_, c)| is_han(*c) || is_script_punctuation(*c)).map(|(at, c)| at + c.len_utf8())?;
        let line = chunk[first..last].trim();
        if line.chars().count() >= 2 {
            readable.push(line.to_owned());
        }
    }
    if !readable.is_empty() {
        let mut out = Vec::with_capacity(readable.len() + 1);
        out.push("提取的可读文字（未还原脚本控制流）".to_owned());
        out.extend(readable);
        return Some(out);
    }
    let mut out = vec![format!("编译脚本 · {}", root.split(',').next().unwrap_or(root))];
    out.push("可识别的字段与取值（未还原脚本控制流）".to_owned());
    for chunk in chunks {
        if chunk.starts_with("NVLMaker.") || chunk.contains("Assembly-CSharp") {
            continue;
        }
        if chunk.len() > 160 || chunk.len() < 2 || !chunk.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
            continue;
        }
        out.push(chunk);
        if out.len() >= 2000 {
            break;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_ast_never_becomes_plain_text() {
        let mut data = vec![0xff];
        let name = b"NVLMaker.ScriptFile, Assembly-CSharp";
        data.extend_from_slice(&(name.len() as u32).to_le_bytes());
        data.extend_from_slice(name);
        data.extend_from_slice(&[0, 5]);
        data.extend_from_slice("所以在白茫茫的山中行走。".as_bytes());
        assert!(plain_text(&data).is_none());
        let lines = reader_lines(&data).unwrap();
        assert!(lines.iter().any(|line| line == "所以在白茫茫的山中行走。"));
    }

    #[test]
    fn rejects_valid_utf8_with_control_bytes() {
        assert!(plain_text(b"init\0over").is_none());
        assert!(plain_text(b"hello\nworld").is_some());
    }

    #[test]
    fn compiled_ui_script_shows_fields_instead_of_binary_controls() {
        let mut data = vec![0xff];
        let name = b"NVLMaker.ScriptObjectExpression, Assembly-CSharp";
        data.extend_from_slice(&(name.len() as u32).to_le_bytes());
        data.extend_from_slice(name);
        data.extend_from_slice(b"\0\x08selfont\x05init\xff\0\x07normal");
        let lines = reader_lines(&data).unwrap();
        assert!(lines.iter().any(|line| line == "selfont"));
        assert!(lines.iter().any(|line| line == "normal"));
        assert!(lines.iter().all(|line| !line.chars().any(char::is_control)));
    }
}
