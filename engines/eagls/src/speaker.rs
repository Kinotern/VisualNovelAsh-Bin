//! EAGLS 说话人头的可逆命名表示与还原。

use anyhow::{Context, Result, bail, ensure};

#[derive(Debug, PartialEq, Eq)]
pub struct Speaker {
    pub name: String,
    pub name_plate: Option<String>,
    pub voice: Option<String>,
    pub lip_layers: Vec<String>,
    pub marker: char,
}

impl Speaker {
    pub fn raw(&self) -> String {
        let mut result = format!("{}{}", self.marker, self.name);
        if let Some(mode) = &self.name_plate {
            result.push(',');
            result.push_str(mode);
        }
        if let Some(voice) = &self.voice {
            result.push('=');
            result.push_str(voice);
            for layer in &self.lip_layers {
                result.push(',');
                result.push_str(layer);
            }
        }
        result
    }

    pub fn named(&self) -> String {
        let mut fields = vec![quoted(&self.name)];
        if let Some(mode) = &self.name_plate {
            fields.push(format!("plate={mode}"));
        }
        if let Some(voice) = &self.voice {
            fields.push(format!("voice={}", quoted(voice)));
        }
        if !self.lip_layers.is_empty() {
            fields.push(format!("lip_layers=[{}]", self.lip_layers.join(", ")));
        }
        if self.marker != '#' {
            fields.push(format!("marker={}", quoted(&self.marker.to_string())));
        }
        format!("name({})", fields.join(", "))
    }
}

/// 按引擎读说话人行（逆向笔记 §9.4）：名字读到 `=` 或行尾；`comma`（g1 一代的 exe，见 [`crate::exe::Exe::comma_speaker`]）时
/// 名字也在 `,` 停，后面到 `=` 为止是一个整数（名字图条）。`=` 之后：语音名到 `,`，再往后是口型层号。
/// 写法不能原样还原的（比如 g1 的 `,` 后面不是整数）是 `None`。
pub fn parse_raw(text: &str, comma: bool) -> Option<Speaker> {
    let marker = text.chars().next().filter(|marker| matches!(marker, '#' | '!'))?;
    let header = &text[marker.len_utf8()..];
    if header.contains(['\r', '\n']) {
        return None;
    }
    let (name, voice) = header.split_once('=').map_or((header, None), |(name, voice)| (name, Some(voice)));
    let (name, name_plate) = match name.split_once(',').filter(|_| comma) {
        Some((name, mode)) if mode.parse::<i32>().is_ok() => (name, Some(mode.to_owned())),
        Some(_) => return None,
        None => (name, None),
    };
    let mut parts = voice.map(|voice| voice.split(','));
    let voice = parts.as_mut().and_then(Iterator::next).map(str::to_owned);
    let lip_layers = parts.into_iter().flatten().map(str::to_owned).collect();
    let speaker = Speaker { name: name.into(), name_plate, voice, lip_layers, marker };
    (speaker.raw() == text).then_some(speaker)
}

/// 排版里的写法 `name("名字", plate=…, voice=…)`：按 g1 的规则拆（老几代的名字里没有 `,数`，拆不出 plate），
/// 写回时原样拼回，排版时核对过能还原（见 [`crate::layout::format`]）。只是写法，不决定语义。
pub fn format(text: &str) -> Option<String> {
    let speaker = parse_raw(text, true).or_else(|| parse_raw(text, false))?;
    let named = speaker.named();
    (parse_named(&named).ok()?.raw() == text).then_some(named)
}

pub fn parse_named(text: &str) -> Result<Speaker> {
    let body = text
        .strip_prefix("name(")
        .or_else(|| text.strip_prefix("speaker("))
        .and_then(|text| text.strip_suffix(')'))
        .context(tr!("名字格式应为 name(\"名字\", ...)", "name header syntax must be name(\"name\", ...)"))?;
    let args = arguments(body)?;
    let first = args.first().context(tr!("speaker 缺少名字", "speaker needs a name"))?;
    let mut speaker = Speaker { name: unquote(first)?, name_plate: None, voice: None, lip_layers: Vec::new(), marker: '#' };
    let mut seen = std::collections::HashSet::new();
    for arg in &args[1..] {
        let (key, value) = arg.split_once('=').context(tr!("说话人参数须为 字段=值", "speaker arguments must use field=value"))?;
        let (key, value) = (key.trim(), value.trim());
        let canonical = if matches!(key, "plate" | "name_plate" | "name_mode") { "plate" } else { key };
        ensure!(seen.insert(canonical), "{}", trf!("重复的说话人字段 {key}", "duplicate speaker field {key}"));
        match key {
            "plate" | "name_plate" | "name_mode" => {
                value.parse::<i32>().context(tr!("name_plate 应为整数", "name_plate must be an integer"))?;
                speaker.name_plate = Some(value.into());
            }
            "voice" => speaker.voice = Some(unquote(value)?),
            "lip_layers" => {
                let body =
                    value.strip_prefix('[').and_then(|value| value.strip_suffix(']')).context(tr!("lip_layers 应为列表", "lip_layers must be a list"))?;
                speaker.lip_layers = if body.trim().is_empty() { Vec::new() } else { arguments(body)?.into_iter().map(str::to_owned).collect() };
            }
            "marker" => {
                let marker = unquote(value)?;
                ensure!(matches!(marker.as_str(), "#" | "!"), "{}", tr!("marker 应为 # 或 !", "marker must be # or !"));
                speaker.marker = if marker == "#" { '#' } else { '!' };
            }
            _ => bail!("{}", trf!("未知的说话人字段 {key}", "unknown speaker field {key}")),
        }
    }
    ensure!(!speaker.name.contains(['\r', '\n', '=', '"']), "{}", tr!("名字含有引擎分隔符", "name contains an engine delimiter"));
    if let Some(voice) = &speaker.voice {
        ensure!(!voice.contains([',', '\r', '\n']), "{}", tr!("语音名称含有引擎分隔符", "voice contains an engine delimiter"));
    }
    ensure!(speaker.lip_layers.is_empty() || speaker.voice.is_some(), "{}", tr!("lip_layers 需要 voice 字段", "lip_layers needs a voice field"));
    for layer in &speaker.lip_layers {
        ensure!(!layer.is_empty() && !layer.contains([',', '\r', '\n', ']', '[']), "{}", tr!("无效的口型层", "invalid lip-sync layer"));
    }
    Ok(speaker)
}

fn arguments(text: &str) -> Result<Vec<&str>> {
    let (mut quoted, mut escaped, mut depth) = (false, false, 0usize);
    let mut start = 0;
    let mut args = Vec::new();
    for (index, ch) in text.char_indices() {
        if quoted {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
        } else {
            match ch {
                '"' => quoted = true,
                '[' => depth += 1,
                ']' => depth = depth.checked_sub(1).context(tr!("多余的 ]", "unexpected ]"))?,
                ',' if depth == 0 => {
                    args.push(text[start..index].trim());
                    start = index + 1;
                }
                _ => {}
            }
        }
    }
    ensure!(!quoted && depth == 0, "{}", tr!("未结束的说话人参数", "unterminated speaker argument"));
    args.push(text[start..].trim());
    Ok(args)
}

fn quoted(text: &str) -> String {
    let mut result = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '"' => result.push_str("\\\""),
            '\t' => result.push_str("\\t"),
            '\r' => result.push_str("\\r"),
            '\n' => result.push_str("\\n"),
            _ => result.push(ch),
        }
    }
    result.push('"');
    result
}

fn unquote(text: &str) -> Result<String> {
    let body =
        text.strip_prefix('"').and_then(|text| text.strip_suffix('"')).context(tr!("名字和语音须用双引号包围", "name and voice must be double-quoted"))?;
    let mut chars = body.chars();
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            ensure!(ch != '"', "{}", tr!("多余的双引号", "unexpected double quote"));
            value.push(ch);
            continue;
        }
        let next = chars.next().context(tr!("未结束的转义符", "unterminated escape"))?;
        value.push(match next {
            '\\' => '\\',
            '"' => '"',
            't' => '\t',
            'r' => '\r',
            'n' => '\n',
            _ => bail!("{}", trf!("未知的转义符 \\{next}", "unknown escape \\{next}")),
        });
    }
    Ok(value)
}

#[cfg(test)]
#[path = "../test/speaker.rs"]
mod tests;
