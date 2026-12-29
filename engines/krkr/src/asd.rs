//! KAG 动画定义脚本（`.asd` — Animation Sequence Definition）解析、宏展开、表达式求值与序列帧切片渲染。
//!
//! 覆盖 KiriKiri / KAG / KAGEX 常见 `.asd` 指令：
//! - 裁剪头注释：`;! clipleft=0 cliptop=0 clipwidth=73 clipheight=73` 与 `;@image storage=... clipwidth=... clipheight=...`
//! - 宏定义与调用：`@macro name=...` … `@endmacro`（支持 `%param` 与 `%param|default` 替换）
//! - 轻量变量与算术：`@eval exp="tf.x = 1920"` 及属性中的 `&tf.x * 2` 数值表达式求值
//! - 帧与控制指令：`@clip`、`@copy`、`@disp`、`@loadcell`、`@option visible=false`、`@wait`、`@loop`、`@jump target=*...`、`@home`、`@s`

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context as _, Result, ensure};
use vnab_core::browse::{AnimStep, Animation, Frame};
use vnab_core::inspect::{InspectReport, MetaSection};

use crate::game::Game;
use crate::images::{self, Image};

const MAX_EXEC_STEPS: usize = 4096;
const MAX_MACRO_DEPTH: usize = 16;

/// 解析后的 `.asd` 脚本静态元信息与时间线程序。
#[derive(Debug, Clone)]
pub struct ParsedAsd {
    pub storage: Option<String>,
    pub initial_clip: Option<(i32, i32, u32, u32)>,
    pub labels: Vec<String>,
    pub ops: Vec<AsdStep>,
    pub looping: bool,
    pub loop_from: usize,
    pub cell_storage: Option<String>,
    /// 若宏展开深度或执行步数达到上限，记录截断原因（向检视报告告警）。
    pub truncated: Option<String>,
}

/// 动画轨迹中的单步视觉状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsdStep {
    Clip { left: i32, top: i32, width: u32, height: u32, delay_ms: u32 },
    Copy { dx: i32, dy: i32, sx: i32, sy: i32, sw: u32, sh: u32, delay_ms: u32 },
    Hidden { delay_ms: u32 },
}

#[derive(Debug, Clone)]
enum Token {
    Label(String),
    Tag { name: String, attrs: Vec<(String, String)> },
}

pub fn parse(text: &str) -> ParsedAsd {
    let mut storage: Option<String> = None;
    let mut initial_clip: Option<(i32, i32, u32, u32)> = None;
    let mut tokens: Vec<Token> = Vec::new();
    let mut labels: Vec<String> = Vec::new();

    for raw in text.trim_start_matches('\u{FEFF}').lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix(';') {
            let c = comment.trim();
            let attr_src = c.strip_prefix('!').or_else(|| c.strip_prefix("@image")).map(str::trim);
            if let Some(s) = attr_src {
                let attrs = parse_attrs(s);
                if let Some(st) = find_attr(&attrs, "storage")
                    && !st.is_empty()
                {
                    storage = Some(st.to_owned());
                }
                let cl = find_attr(&attrs, "clipleft").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                let ct = find_attr(&attrs, "cliptop").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                let cw = find_attr(&attrs, "clipwidth").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                let ch = find_attr(&attrs, "clipheight").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                if cw > 0 && ch > 0 {
                    initial_clip = Some((cl, ct, cw, ch));
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix('*') {
            let label = rest.split('|').next().unwrap_or(rest).trim().to_ascii_lowercase();
            if !label.is_empty() {
                let full = format!("*{label}");
                if !labels.contains(&full) {
                    labels.push(full.clone());
                }
                tokens.push(Token::Label(full));
            }
            continue;
        }
        if let Some(tag_src) = line.strip_prefix('@') {
            if let Some(t) = parse_tag(tag_src) {
                tokens.push(t);
            }
            continue;
        }
        let mut rest = line;
        while let Some(open) = rest.find('[') {
            let after = &rest[open + 1..];
            let Some(close) = find_closing_bracket(after) else { break };
            if let Some(t) = parse_tag(&after[..close]) {
                tokens.push(t);
            }
            rest = &after[close + 1..];
        }
    }

    let mut macros: HashMap<String, Vec<Token>> = HashMap::new();
    let mut body: Vec<Token> = Vec::new();
    let mut cur_macro: Option<(String, Vec<Token>)> = None;
    for tok in tokens {
        match &tok {
            Token::Tag { name, attrs } if name == "macro" => {
                if let Some(mn) = find_attr(attrs, "name") {
                    cur_macro = Some((mn.to_ascii_lowercase(), Vec::new()));
                }
            }
            Token::Tag { name, .. } if name == "endmacro" => {
                if let Some((mn, mbody)) = cur_macro.take() {
                    macros.insert(mn, mbody);
                }
            }
            _ => match &mut cur_macro {
                Some((_, mbody)) => mbody.push(tok),
                None => body.push(tok),
            },
        }
    }

    let mut truncated: Option<String> = None;
    let flat = expand_macros(&body, &macros, 0, &mut truncated);
    let (ops, looping, loop_from, cell_storage) = execute_tokens(&flat, initial_clip, &mut truncated);
    ParsedAsd { storage, initial_clip, labels, ops, looping, loop_from, cell_storage, truncated }
}

fn find_closing_bracket(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == ']' => return Some(i),
            None => {}
        }
    }
    None
}

fn parse_tag(src: &str) -> Option<Token> {
    let s = src.trim();
    if s.is_empty() {
        return None;
    }
    let split_at = s.find(|c: char| c.is_ascii_whitespace()).unwrap_or(s.len());
    let name = s[..split_at].to_ascii_lowercase();
    let attrs = parse_attrs(s[split_at..].trim());
    Some(Token::Tag { name, attrs })
}

fn parse_attrs(mut s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            break;
        }
        let key_end = s.find(|c: char| c == '=' || c.is_ascii_whitespace()).unwrap_or(s.len());
        let key = s[..key_end].to_ascii_lowercase();
        s = s[key_end..].trim_start();
        if let Some(after_eq) = s.strip_prefix('=') {
            s = after_eq.trim_start();
            let val = if let Some(q) = s.chars().next().filter(|&c| c == '"' || c == '\'') {
                let inner = &s[q.len_utf8()..];
                if let Some(end) = inner.find(q) {
                    s = &inner[end + q.len_utf8()..];
                    inner[..end].to_owned()
                } else {
                    s = "";
                    inner.to_owned()
                }
            } else {
                let val_end = s.find(|c: char| c.is_ascii_whitespace()).unwrap_or(s.len());
                let v = s[..val_end].to_owned();
                s = &s[val_end..];
                v
            };
            if !key.is_empty() {
                out.push((key, val));
            }
        } else if !key.is_empty() {
            out.push((key, "true".to_owned()));
        }
    }
    out
}

fn find_attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn expand_macros(tokens: &[Token], macros: &HashMap<String, Vec<Token>>, depth: usize, truncated: &mut Option<String>) -> Vec<Token> {
    if depth >= MAX_MACRO_DEPTH {
        truncated.get_or_insert_with(|| trf!("宏展开达到最大嵌套深度（{MAX_MACRO_DEPTH}）", "Macro expansion hit max depth ({MAX_MACRO_DEPTH})"));
        return tokens.to_vec();
    }
    let mut out = Vec::with_capacity(tokens.len());
    for tok in tokens {
        match tok {
            Token::Tag { name, attrs } if macros.contains_key(name) => {
                if let Some(mbody) = macros.get(name) {
                    let subst: Vec<Token> = mbody
                        .iter()
                        .map(|mt| match mt {
                            Token::Label(l) => Token::Label(l.clone()),
                            Token::Tag { name: mn, attrs: ma } => Token::Tag {
                                name: mn.clone(),
                                attrs: ma
                                    .iter()
                                    .map(|(k, v)| {
                                        let nv = if let Some(rest) = v.strip_prefix('%') {
                                            let (pname, def) = rest.split_once('|').unwrap_or((rest, ""));
                                            find_attr(attrs, &pname.to_ascii_lowercase()).unwrap_or(def).to_owned()
                                        } else {
                                            v.clone()
                                        };
                                        (k.clone(), nv)
                                    })
                                    .collect(),
                            },
                        })
                        .collect();
                    out.extend(expand_macros(&subst, macros, depth + 1, truncated));
                }
            }
            _ => out.push(tok.clone()),
        }
    }
    out
}

fn eval_num(expr: &str, vars: &HashMap<String, f64>) -> Option<f64> {
    let s = expr.trim();
    let s = s.strip_prefix('&').unwrap_or(s).trim();
    let mut p = ExprParser { src: s, pos: 0, vars };
    let v = p.parse_add()?;
    p.skip_ws();
    (p.pos == p.src.len() && v.is_finite()).then_some(v)
}

struct ExprParser<'a> {
    src: &'a str,
    pos: usize,
    vars: &'a HashMap<String, f64>,
}

impl ExprParser<'_> {
    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_ascii_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }
    fn parse_add(&mut self) -> Option<f64> {
        let mut lhs = self.parse_mul()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    lhs += self.parse_mul()?;
                }
                Some('-') => {
                    self.pos += 1;
                    lhs -= self.parse_mul()?;
                }
                _ => return Some(lhs),
            }
        }
    }
    fn parse_mul(&mut self) -> Option<f64> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    lhs *= self.parse_unary()?;
                }
                Some('/') => {
                    self.pos += 1;
                    let r = self.parse_unary()?;
                    lhs = if r.abs() > 1e-12 { lhs / r } else { 0.0 };
                }
                Some('%') => {
                    self.pos += 1;
                    let r = self.parse_unary()?;
                    lhs = if r.abs() > 1e-12 { lhs % r } else { 0.0 };
                }
                _ => return Some(lhs),
            }
        }
    }
    fn parse_unary(&mut self) -> Option<f64> {
        self.skip_ws();
        match self.peek() {
            Some('+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some('-') => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            _ => self.parse_atom(),
        }
    }
    fn parse_atom(&mut self) -> Option<f64> {
        self.skip_ws();
        if self.peek() == Some('(') {
            self.pos += 1;
            let v = self.parse_add()?;
            self.skip_ws();
            if self.peek() != Some(')') {
                return None;
            }
            self.pos += 1;
            return Some(v);
        }
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.') {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        let tok = &self.src[start..self.pos];
        if tok.is_empty() {
            return None;
        }
        if let Ok(n) = tok.parse::<f64>() {
            return Some(n);
        }
        self.vars.get(&tok.to_ascii_lowercase()).copied()
    }
}

fn eval_i32(attrs: &[(String, String)], key: &str, vars: &HashMap<String, f64>, default: i32) -> i32 {
    find_attr(attrs, key).and_then(|v| eval_num(v, vars)).map(|n| n.round() as i32).unwrap_or(default)
}

fn eval_u32(attrs: &[(String, String)], key: &str, vars: &HashMap<String, f64>, default: u32) -> u32 {
    find_attr(attrs, key).and_then(|v| eval_num(v, vars)).map(|n| n.round().max(0.0) as u32).unwrap_or(default)
}

fn execute_tokens(tokens: &[Token], initial_clip: Option<(i32, i32, u32, u32)>, truncated: &mut Option<String>) -> (Vec<AsdStep>, bool, usize, Option<String>) {
    let mut label_pos: HashMap<String, usize> = HashMap::new();
    for (idx, t) in tokens.iter().enumerate() {
        if let Token::Label(l) = t {
            label_pos.entry(l.clone()).or_insert(idx);
        }
    }

    let mut vars: HashMap<String, f64> = HashMap::new();
    let mut ops: Vec<AsdStep> = Vec::new();
    let mut visited_label_op: HashMap<String, usize> = HashMap::new();
    let mut looping = false;
    let mut loop_from = 0usize;
    let mut cell_storage: Option<String> = None;

    let (init_l, init_t, init_w, init_h) = initial_clip.unwrap_or((0, 0, 0, 0));
    let mut cur_clip = (init_l, init_t, init_w, init_h);
    let mut cur_visible = true;
    let mut pending_wait = 0u32;
    let mut pc = 0usize;
    let mut steps = 0usize;
    let mut has_any_wait = false;
    let script_has_wait = tokens.iter().any(|t| matches!(t, Token::Tag { name, .. } if name == "wait"));

    while pc < tokens.len() && steps < MAX_EXEC_STEPS {
        steps += 1;
        match &tokens[pc] {
            Token::Label(l) => {
                visited_label_op.entry(l.clone()).or_insert(ops.len());
                pc += 1;
            }
            Token::Tag { name, attrs } => match name.as_str() {
                "eval" => {
                    if let Some(exp) = find_attr(attrs, "exp")
                        && let Some((lhs, rhs)) = exp.split_once('=')
                        && !lhs.ends_with('!')
                        && !lhs.ends_with('<')
                        && !lhs.ends_with('>')
                        && !rhs.starts_with('=')
                    {
                        let var = lhs.trim().to_ascii_lowercase();
                        if var.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
                            && let Some(v) = eval_num(rhs, &vars)
                        {
                            vars.insert(var, v);
                        }
                    }
                    pc += 1;
                }
                "loadcell" => {
                    if let Some(st) = find_attr(attrs, "storage")
                        && !st.is_empty()
                    {
                        cell_storage = Some(st.to_owned());
                    }
                    pc += 1;
                }
                "wait" => {
                    let ms = eval_u32(attrs, "time", &vars, 100).max(1);
                    has_any_wait = true;
                    if let Some(last) = ops.last_mut() {
                        match last {
                            AsdStep::Clip { delay_ms, .. } | AsdStep::Copy { delay_ms, .. } | AsdStep::Hidden { delay_ms } => {
                                *delay_ms = delay_ms.saturating_add(ms);
                            }
                        }
                    } else if cur_visible {
                        ops.push(AsdStep::Clip { left: cur_clip.0, top: cur_clip.1, width: cur_clip.2, height: cur_clip.3, delay_ms: ms });
                    } else {
                        ops.push(AsdStep::Hidden { delay_ms: ms });
                    }
                    pending_wait = ms;
                    pc += 1;
                }
                "clip" => {
                    let l = eval_i32(attrs, "left", &vars, cur_clip.0);
                    let t = eval_i32(attrs, "top", &vars, cur_clip.1);
                    let w = eval_u32(attrs, "width", &vars, cur_clip.2);
                    let h = eval_u32(attrs, "height", &vars, cur_clip.3);
                    cur_clip = (l, t, w, h);
                    cur_visible = true;
                    ops.push(AsdStep::Clip { left: l, top: t, width: w, height: h, delay_ms: 0 });
                    pc += 1;
                }
                "copy" => {
                    let dx = eval_i32(attrs, "dx", &vars, 0);
                    let dy = eval_i32(attrs, "dy", &vars, 0);
                    let sx = eval_i32(attrs, "sx", &vars, 0);
                    let sy = eval_i32(attrs, "sy", &vars, 0);
                    let sw = eval_u32(attrs, "sw", &vars, cur_clip.2);
                    let sh = eval_u32(attrs, "sh", &vars, cur_clip.3);
                    cur_visible = true;
                    ops.push(AsdStep::Copy { dx, dy, sx, sy, sw, sh, delay_ms: 0 });
                    pc += 1;
                }
                "option" => {
                    if let Some(vis) = find_attr(attrs, "visible") {
                        cur_visible = !vis.eq_ignore_ascii_case("false") && vis != "0";
                        if !cur_visible {
                            ops.push(AsdStep::Hidden { delay_ms: 0 });
                        }
                    }
                    pc += 1;
                }
                "loop" => {
                    looping = true;
                    loop_from = 0;
                    pc += 1;
                }
                "jump" => {
                    let target = find_attr(attrs, "target").map(|s| {
                        let low = s.trim().to_ascii_lowercase();
                        if low.starts_with('*') { low } else { format!("*{low}") }
                    });
                    if let Some(tgt) = target {
                        if let Some(&op_idx) = visited_label_op.get(&tgt) {
                            looping = true;
                            loop_from = op_idx;
                            break;
                        }
                        if let Some(&next_pc) = label_pos.get(&tgt) {
                            pc = next_pc;
                            continue;
                        }
                    }
                    pc += 1;
                }
                "s" => {
                    if script_has_wait {
                        break;
                    }
                    pc += 1;
                }
                _ => {
                    pc += 1;
                }
            },
        }
    }

    if pc < tokens.len() && steps >= MAX_EXEC_STEPS {
        truncated.get_or_insert_with(|| trf!("动画脚本执行达到步数上限（{MAX_EXEC_STEPS}）", "Animation script execution hit step limit ({MAX_EXEC_STEPS})"));
    }

    if let Some(last) = ops.last() {
        let last_zero = match last {
            AsdStep::Clip { delay_ms, .. } | AsdStep::Copy { delay_ms, .. } | AsdStep::Hidden { delay_ms } => *delay_ms == 0,
        };
        if last_zero && has_any_wait {
            let same_as_loop_start = looping && ops.get(loop_from).is_some_and(|first| same_visual(first, last));
            if same_as_loop_start && ops.len() > 1 {
                ops.pop();
            } else if let Some(last_mut) = ops.last_mut() {
                let fallback = pending_wait.max(80);
                match last_mut {
                    AsdStep::Clip { delay_ms, .. } | AsdStep::Copy { delay_ms, .. } | AsdStep::Hidden { delay_ms } => *delay_ms = fallback,
                }
            }
        }
    }

    if !has_any_wait {
        ops.retain(|op| !matches!(op, AsdStep::Hidden { .. }));
    }
    if ops.is_empty() {
        looping = false;
        loop_from = 0;
    } else if loop_from >= ops.len() {
        loop_from = 0;
    }

    (ops, looping, loop_from, cell_storage)
}

fn same_visual(a: &AsdStep, b: &AsdStep) -> bool {
    match (a, b) {
        (AsdStep::Clip { left: l1, top: t1, width: w1, height: h1, .. }, AsdStep::Clip { left: l2, top: t2, width: w2, height: h2, .. }) => {
            (l1, t1, w1, h1) == (l2, t2, w2, h2)
        }
        (
            AsdStep::Copy { dx: dx1, dy: dy1, sx: sx1, sy: sy1, sw: sw1, sh: sh1, .. },
            AsdStep::Copy { dx: dx2, dy: dy2, sx: sx2, sy: sy2, sw: sw2, sh: sh2, .. },
        ) => (dx1, dy1, sx1, sy1, sw1, sh1) == (dx2, dy2, sx2, sy2, sw2, sh2),
        (AsdStep::Hidden { .. }, AsdStep::Hidden { .. }) => true,
        _ => false,
    }
}

/// 依据底图（以及可选 cell 贴图）渲染 `.asd` 序列帧，产出去重后的帧表、动画播放指令与检视报告。
pub fn render(parsed: &ParsedAsd, base: &Image, cell: Option<&Image>) -> Result<(Vec<Frame>, Animation, InspectReport)> {
    ensure!(base.width > 0 && base.height > 0, "{}", tr!("动画底图为空", "Animation base sheet is empty"));
    ensure!(!parsed.ops.is_empty(), "{}", tr!("未在 .asd 中解析出动画步骤", "No animation steps found in .asd"));

    let (def_w, def_h) = infer_cell_size(parsed, base);
    let mut frames: Vec<Frame> = Vec::new();
    let mut clip_cache: BTreeMap<(i32, i32, u32, u32), usize> = BTreeMap::new();
    let mut steps: Vec<AnimStep> = Vec::with_capacity(parsed.ops.len());
    let mut canvas = base.clone();

    for op in &parsed.ops {
        match *op {
            AsdStep::Hidden { delay_ms } => {
                steps.push(AnimStep { frame: None, ticks: delay_ms });
            }
            AsdStep::Clip { left, top, width, height, delay_ms } => {
                let cw = if width > 0 { width } else { def_w };
                let ch = if height > 0 { height } else { def_h };
                let key = (left, top, cw, ch);
                let idx = match clip_cache.get(&key) {
                    Some(&i) => i,
                    None => {
                        let cropped = crop_rgba(base, left, top, cw, ch);
                        let i = frames.len();
                        frames.push(Frame { width: cw, height: ch, channels: 4, pixels: cropped, delay_ms });
                        clip_cache.insert(key, i);
                        i
                    }
                };
                steps.push(AnimStep { frame: Some(idx), ticks: delay_ms });
            }
            AsdStep::Copy { dx, dy, sx, sy, sw, sh, delay_ms } => {
                let src_img = cell.unwrap_or(base);
                let cw = if sw > 0 { sw } else { src_img.width };
                let ch = if sh > 0 { sh } else { src_img.height };
                blit_rgba(&mut canvas, src_img, dx, dy, sx, sy, cw, ch);
                let i = frames.len();
                frames.push(Frame { width: canvas.width, height: canvas.height, channels: 4, pixels: canvas.rgba.clone(), delay_ms });
                steps.push(AnimStep { frame: Some(i), ticks: delay_ms });
            }
        }
    }

    ensure!(!frames.is_empty(), "{}", tr!("未能切出有效动画帧", "No valid animation frames could be sliced"));

    let total_ticks: u64 = steps.iter().map(|s| u64::from(s.ticks)).sum();
    let anim = if total_ticks > 0 {
        Animation { audio: None, steps, ticks_per_second: 1000.0, looping: parsed.looping, loop_from: parsed.loop_from }
    } else {
        let fallback_steps = steps.into_iter().map(|s| AnimStep { frame: s.frame, ticks: 500 }).collect();
        Animation { audio: None, steps: fallback_steps, ticks_per_second: 1000.0, looping: false, loop_from: 0 }
    };

    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("asd_header", tr!("KAG 序列帧动画（.asd）", "KAG Animation Sequence (.asd)"));
    hdr.push(tr!("底图尺寸", "Sprite sheet"), format!("{} × {}", base.width, base.height));
    hdr.push(tr!("单帧画布", "Frame canvas"), format!("{} × {}", frames[0].width, frames[0].height));
    hdr.push(tr!("独立帧 / 步骤", "Unique frames / steps"), format!("{} / {}", frames.len(), anim.steps.len()));
    hdr.push(
        tr!("循环", "Looping"),
        if anim.looping { trf!("是（从第 {} 步起）", "Yes (from step {})", anim.loop_from + 1) } else { tr!("否", "No").to_owned() },
    );
    if total_ticks > 0 {
        hdr.push(tr!("单圈总时长", "Cycle duration"), format!("{:.2} s ({total_ticks} ms)", total_ticks as f64 / 1000.0));
    } else {
        hdr.push(tr!("时序说明", "Timing"), tr!("无 @wait（静态状态表，预览按 500 ms/状态切帧）", "No @wait (static state sheet, previewed at 500 ms/state)"));
    }
    if let Some(msg) = &parsed.truncated {
        hdr.push_warn(tr!("解析截断", "Truncated"), msg, None);
        rep.warnings.push(msg.clone());
    }
    if !parsed.labels.is_empty() {
        hdr.push(tr!("标签", "Labels"), parsed.labels.join(", "));
    }
    if let Some(st) = &parsed.storage {
        hdr.push(tr!("声明底图", "Declared storage"), st.clone());
    }
    if let Some(cs) = &parsed.cell_storage {
        hdr.push(tr!("单元贴图 (@loadcell)", "Cell sheet (@loadcell)"), cs.clone());
    }
    rep.push_section(hdr);

    Ok((frames, anim, rep))
}

fn infer_cell_size(parsed: &ParsedAsd, base: &Image) -> (u32, u32) {
    if let Some((_, _, w, h)) = parsed.initial_clip
        && w > 0
        && h > 0
    {
        return (w.min(base.width), h.min(base.height));
    }
    let mut xs: Vec<i32> = Vec::new();
    let mut ys: Vec<i32> = Vec::new();
    for op in &parsed.ops {
        if let AsdStep::Clip { left, top, width, height, .. } = *op {
            if width > 0 && height > 0 {
                return (width.min(base.width), height.min(base.height));
            }
            xs.push(left);
            ys.push(top);
        }
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    let dx = xs.windows(2).map(|w| (w[1] - w[0]).unsigned_abs()).filter(|&d| d > 0).min();
    let dy = ys.windows(2).map(|w| (w[1] - w[0]).unsigned_abs()).filter(|&d| d > 0).min();
    let w = dx.unwrap_or(base.width).min(base.width).max(1);
    let h = dy.unwrap_or(base.height).min(base.height).max(1);
    (w, h)
}

fn crop_rgba(img: &Image, left: i32, top: i32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let sw = img.width as usize;
    let sh = img.height as usize;
    for y in 0..h as usize {
        let sy = top + y as i32;
        if sy < 0 || sy as usize >= sh {
            continue;
        }
        for x in 0..w as usize {
            let sx = left + x as i32;
            if sx < 0 || sx as usize >= sw {
                continue;
            }
            let si = (sy as usize * sw + sx as usize) * 4;
            let di = (y * w as usize + x) * 4;
            out[di..di + 4].copy_from_slice(&img.rgba[si..si + 4]);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn blit_rgba(dst: &mut Image, src: &Image, dx: i32, dy: i32, sx: i32, sy: i32, w: u32, h: u32) {
    let dw = dst.width as usize;
    let dh = dst.height as usize;
    let sw = src.width as usize;
    let sh = src.height as usize;
    for y in 0..h as usize {
        let ty = dy + y as i32;
        let fy = sy + y as i32;
        if ty < 0 || fy < 0 || ty as usize >= dh || fy as usize >= sh {
            continue;
        }
        for x in 0..w as usize {
            let tx = dx + x as i32;
            let fx = sx + x as i32;
            if tx < 0 || fx < 0 || tx as usize >= dw || fx as usize >= sw {
                continue;
            }
            let si = (fy as usize * sw + fx as usize) * 4;
            let di = (ty as usize * dw + tx as usize) * 4;
            dst.rgba[di..di + 4].copy_from_slice(&src.rgba[si..si + 4]);
        }
    }
}

/// 在游戏封包中为 `.asd` 查找伴生底图（优先使用 `;@image storage=...`，否则匹配同名图像扩展名）。
pub fn find_companion_image(game: &Game, asd_name: &str, parsed: &ParsedAsd) -> Option<(usize, usize)> {
    const IMAGE_EXTS: &[&str] = &["tlg", "png", "bmp", "webp", "jpg", "jpeg", "gif"];
    let stem = asd_name.rsplit('/').next().unwrap_or(asd_name);
    let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
    let mut candidates = Vec::new();
    if let Some(st) = &parsed.storage {
        candidates.push(st.as_str());
    }
    candidates.push(stem);
    for base in candidates {
        if let Some(at) = game.find(base) {
            return Some(at);
        }
        for ext in IMAGE_EXTS {
            if let Some(at) = game.find(&format!("{base}.{ext}")) {
                return Some(at);
            }
        }
    }
    None
}

/// 在游戏中查找同名的 `.asd` 动画脚本成员。
pub fn find_companion_asd(game: &Game, image_name: &str) -> Option<(usize, usize)> {
    let stem = image_name.rsplit('/').next().unwrap_or(image_name);
    let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
    game.find(&format!("{stem}.asd"))
}

/// 从游戏成员解码并渲染完整的 `.asd` 动画序列。
pub fn load_in_game(game: &Game, asd_text: &str, asd_name: &str) -> Result<(Vec<Frame>, Animation, InspectReport)> {
    let parsed = parse(asd_text);
    let img_at = find_companion_image(game, asd_name, &parsed)
        .with_context(|| trf!("找不到 {asd_name} 对应的序列帧底图", "Companion sprite sheet for {asd_name} not found"))?;
    let base_bytes = game.picture(img_at.0, img_at.1)?;
    let base = images::decode(&base_bytes)?;
    let cell = if let Some(cs) = &parsed.cell_storage {
        let mut found = game.find(cs);
        if found.is_none() {
            for ext in crate::override_rules::CORE_IMAGE_EXTS {
                if let Some(at) = game.find(&format!("{cs}.{ext}")) {
                    found = Some(at);
                    break;
                }
            }
        }
        match found {
            Some((a, i)) => {
                let bytes = game.picture(a, i).with_context(|| trf!("无法读取单元贴图 {cs}", "Cannot read cell sheet {cs}"))?;
                Some(images::decode(&bytes).with_context(|| trf!("无法解码单元贴图 {cs}", "Cannot decode cell sheet {cs}"))?)
            }
            None => None,
        }
    } else {
        None
    };
    render(&parsed, &base, cell.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(w: u32, h: u32) -> Image {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                rgba[o] = (x % 256) as u8;
                rgba[o + 1] = (y % 256) as u8;
                rgba[o + 2] = 200;
                rgba[o + 3] = 255;
            }
        }
        Image { width: w, height: h, rgba }
    }

    #[test]
    fn parses_macro_loop_asd() {
        let src = r#"
@macro name="clip2"
@wait time=80
@clip left=%left top=0
@endmacro
*loop
@clip2 left=31
@clip2 left=62
@clip2 left=0
@jump target=*loop
;@image storage=g_icon_auto clipleft=0 cliptop=0 clipwidth=31 clipheight=23
"#;
        let parsed = parse(src);
        assert_eq!(parsed.storage.as_deref(), Some("g_icon_auto"));
        assert_eq!(parsed.initial_clip, Some((0, 0, 31, 23)));
        assert!(parsed.looping);
        let (frames, anim, rep) = render(&parsed, &sheet(93, 23), None).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!((frames[0].width, frames[0].height), (31, 23));
        assert!(anim.looping);
        assert_eq!(anim.steps.len(), 3);
        assert_eq!(anim.steps[0].ticks, 80);
        assert!(!rep.is_empty());
    }

    #[test]
    fn parses_eval_arithmetic_asd() {
        let src = r#"
*start
@eval exp="tf.ef_gryph_X = 64"
@wait time=80
@clip left="&tf.ef_gryph_X" top=0
@wait time=80
@clip left="&tf.ef_gryph_X * 2" top=0
@wait time=80
@clip left=0 top=0
@jump target=*start
"#;
        let parsed = parse(src);
        assert!(parsed.looping);
        let (frames, anim, _) = render(&parsed, &sheet(192, 48), None).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!((frames[0].width, frames[0].height), (64, 48));
        assert_eq!(anim.steps.len(), 3);
        assert_eq!(frames[1].pixels[0], 64);
    }

    #[test]
    fn parses_state_sheet_without_wait() {
        let src = r#"
;! clipleft=0 cliptop=0 clipwidth=32 clipheight=32
@option visible=false
@s
*skip
@clip left=0 top=0
@s
*auto
@clip left=0 top=32
@s
"#;
        let parsed = parse(src);
        let (frames, anim, _) = render(&parsed, &sheet(32, 64), None).unwrap();
        assert_eq!(frames.len(), 2);
        assert!(!anim.looping);
        assert_eq!(frames[1].pixels[1], 32);
    }
}
