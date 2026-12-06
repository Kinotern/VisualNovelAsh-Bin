//! 翻译文本（◇◆ 双行格式）：一个脚本一个文本，按脚本里的顺序一条一条列出。
//!
//! ```text
//! ◇00000000◇name◇絵夢                 ◆00000000◆name◆绘梦        说话人：`#名字` 语句里的名字（在哪出现就在哪改）
//! ◇00000001◇msg◇「せ、センパイ……」     ◆00000001◆msg◆译文          一句正文：`&编号"……"`
//! // 71(0,
//! ◇00000002◇str◇助ける                ◆00000002◆str◆译文          命令参数里显示给玩家的字符串（选项、标题等）
//! ```
//!
//! 三种东西要翻译，都按引擎的语法和命令表找：
//!
//! | 种类 | 脚本里的写法 | 取哪一段 |
//! |---|---|---|
//! | `msg` | `&编号"正文"`、`&编号'正文'` | 引号里面；句中的码（`(e)` 换行、`(y=注音)` 等）照抄 |
//! | `name` | `#名字…`、`!名字…`（到行尾） | 引擎读名字的规则（[`crate::speaker::parse_raw`]）：名字到 `=`；g1 一代的 exe 名字也在 `,` 停。`#:变量` 也列出，但改不了 |
//! | `str` | 命令参数里的 `"字符串"` | 只列引擎拿来显示的：`47` 章节标题、`71` 选项的两段文字、`143` / `161` 当前正文、`151` 名字格式表的名字和格式；
//! |  |  | 还有 `52` / `59` 赋给“显示用的字符串变量”的字面值——变量用在上面这些位置、或在正文 / 说话人里被展开（`_名` `@名` `:名`），沿 `52` / `54` / `59` 往回追 |
//!
//! - ◇ 行是原文，导入只读 ◆ 行；`//`、`;` 开头的行是注释。编号是这个脚本里的第几条。
//! - 回注是把译文放回原来的位置，脚本其余部分一个字节不动；没写 ◆ 行的条目保持原文。导入要求 ◆ 行的编号、种类、
//!   ◇ 行的原文都和现在的脚本对得上，对不上就报错（文本是旧版本导出的、或脚本变了：重新导出）。
//! - 译文里不能有括它的那种引号；名字里不能有 `=`（g1 还有 `,`），开头不能是 `:`。
//! - 引擎跳过一个块时逐字节数花括号、不看引号，所以译文里半角 `{` `}` 的个数必须和原文一样。
//! - 正文里半角的 `_名` `@名` `:名` 会被引擎当变量展开（逆向笔记 §5.1）：译文只能用原文里有的变量；`(` 开头的是句中代码，
//!   只能是引擎认的几种（`(e)` `(r)` `(c=…)` `(s=…)` `(f=…)` `(y=…)` `(h)`）；`<` 是原样段的开头，不能比原文多。都报错，不提醒了事。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::Range;

use anyhow::{Result, bail, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Name,
    Msg,
    Str,
}

impl Kind {
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::Msg => "msg",
            Kind::Str => "str",
        }
    }
}

/// 脚本正文里要翻译的一段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub kind: Kind,
    /// 在正文（解码后的字符串）里的字节范围。
    pub range: Range<usize>,
    /// `str`：所在语句的开头（到这个字符串为止），给人看的。
    pub context: Range<usize>,
}

/// 显示文字的命令参数：(命令号, 第几个参数)。依据逆向笔记 §3 的命令表。
const DISPLAY_ARGS: [(u32, usize); 7] = [(47, 0), (71, 1), (71, 2), (143, 0), (161, 0), (151, 1), (151, 2)];

fn line_end(b: &[u8], from: usize) -> usize {
    from + b[from..].iter().position(|&c| c == b'\r' || c == b'\n').unwrap_or(b.len() - from)
}

/// 文字里被引擎展开的变量（`_名` `@名` `:名`，名字到下一个非 ASCII 字符、`(` 或结尾为止，逆向笔记 §9.7），小写。
pub fn expanded_vars(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if matches!(b[i], b'_' | b'@' | b':') {
            let end = i + 1 + b[i + 1..].iter().position(|&c| c >= 0x80 || c == b'(').unwrap_or(b.len() - i - 1);
            out.push(text[i..end].to_lowercase());
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// 一条命令语句开头 `号(参数,…` 到字符串之前：(命令号, 这是第几个参数, 第一个参数的原文)。
fn command_arg(ctx: &str) -> Option<(u32, usize, String)> {
    let t = ctx.trim_start();
    let d = t.bytes().take_while(u8::is_ascii_digit).count();
    let num: u32 = t[..d].parse().ok()?;
    let rest = t[d..].strip_prefix('(')?;
    let (mut k, mut quoted, mut first, mut depth) = (0usize, false, String::new(), 0i32);
    for c in rest.chars() {
        match c {
            '"' => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                k += 1;
                continue;
            }
            _ => {}
        }
        if k == 0 {
            first.push(c);
        }
    }
    Some((num, k, first.trim().trim_matches('"').to_lowercase()))
}

/// 全游戏里“显示用的字符串变量”（小写的名字）：用在显示文字的命令参数里、在正文 / 说话人里被展开的，
/// 再沿 `52(目标, 源)`、`54(目标, 源, …)`、`59(目标, 格式, 参数…)` 往回追到给它们赋值的变量。`bodies` 是全部脚本的正文。
#[derive(Debug, Clone, Default)]
pub struct Display {
    vars: HashSet<String>,
}

fn var_name(o: &crate::vm::Operand) -> Option<String> {
    match o {
        crate::vm::Operand::Var(v) => Some(v.name.to_lowercase()),
        crate::vm::Operand::Str(s) if s.starts_with(['_', '@', ':']) => match crate::vm::operand(s) {
            crate::vm::Operand::Var(v) => Some(v.name.to_lowercase()),
            _ => None,
        },
        _ => None,
    }
}

impl Display {
    pub fn of<'a>(bodies: impl IntoIterator<Item = &'a str>, comma: bool) -> Self {
        let mut vars: HashSet<String> = HashSet::new();
        // 赋值的边：目标 → 源变量列表（邻接表，后续 O(V+E) 广度优先传播）。
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        for body in bodies {
            // 正文、说话人里展开的变量。
            for s in raw_spans(body, comma) {
                if matches!(s.kind, Kind::Msg | Kind::Name) {
                    vars.extend(expanded_vars(&body[s.range.clone()]));
                }
            }
            for ins in crate::vm::Program::parse(body).code {
                let crate::vm::Ins::Cmd { num, args } = ins else { continue };
                for (n, k) in DISPLAY_ARGS {
                    if num == n
                        && let Some(v) = args.get(k).and_then(var_name)
                    {
                        vars.insert(v);
                    }
                }
                if matches!(num, 52 | 54 | 59)
                    && let Some(dst) = args.first().and_then(var_name)
                {
                    let srcs = adj.entry(dst).or_default();
                    for a in args.iter().skip(1) {
                        if let Some(src) = var_name(a) {
                            srcs.push(src);
                        }
                    }
                }
            }
        }
        let mut queue: Vec<String> = vars.iter().cloned().collect();
        while let Some(dst) = queue.pop() {
            if let Some(srcs) = adj.get(&dst) {
                for src in srcs {
                    if vars.insert(src.clone()) {
                        queue.push(src.clone());
                    }
                }
            }
        }
        Self { vars }
    }

    /// 命令 `num` 的第 `k` 个参数（第一个参数是 `first`）上的字面字符串是不是显示给玩家的文字。
    fn shows(&self, num: u32, k: usize, first: &str) -> bool {
        DISPLAY_ARGS.contains(&(num, k)) || matches!(num, 52 | 59) && k >= 1 && self.vars.contains(first)
    }
}

/// 正文、说话人和全部引号括起来的参数字符串，按出现的顺序；参数字符串先记成 `Str`。
fn raw_spans(body: &str, comma: bool) -> Vec<Span> {
    let b = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    // 当前语句的开头：行首，或上一个 `)`、`;`、`}`、`{`、正文之后。
    let mut stmt = 0;
    // 圆括号的层数：括号里是参数和条件式，`!` 在那里是“不等于”，不是说话人。
    let mut depth = 0u32;
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'') => {
                let digits = b[..i].iter().rev().take_while(|c| c.is_ascii_digit()).count();
                let is_msg = i > digits && b[i - digits - 1] == b'&';
                if q == b'\'' && !is_msg {
                    i += 1;
                    continue;
                }
                let start = i + 1;
                let end = start + b[start..].iter().position(|&c| c == q).unwrap_or(b.len() - start);
                out.push(Span { kind: if is_msg { Kind::Msg } else { Kind::Str }, range: start..end, context: stmt..i });
                i = (end + 1).min(b.len());
                if is_msg {
                    stmt = i;
                }
            }
            // 注释（到行尾）、回想里的注释文、标签：里面的东西不看。
            b'/' | b';' | b'~' | b'$' if i == stmt => i = line_end(b, i),
            // 说话人只在语句开头；式子里的 `!`（逆波兰式的“不等于”）不是。
            b'#' | b'!' if depth == 0 && i == stmt => {
                let end = line_end(b, i);
                if let Some(sp) = crate::speaker::parse_raw(&body[i..end], comma) {
                    let len = sp.name.len();
                    if len > 0 {
                        out.push(Span { kind: Kind::Name, range: i + 1..i + 1 + len, context: 0..0 });
                    }
                }
                i = end;
                stmt = i;
            }
            c => {
                i += 1;
                match c {
                    b'(' => depth += 1,
                    b')' => depth = depth.saturating_sub(1),
                    b'\n' => depth = 0,
                    _ => {}
                }
                if matches!(c, b')' | b';' | b'{' | b'}' | b'\n' | b'\r' | b'\t' | b' ') && depth == 0 {
                    stmt = i;
                }
            }
        }
    }
    out
}

/// 找出正文里全部要翻译的段，按出现的顺序。引号到结尾都没闭合时报错。
pub fn spans(body: &str, display: &Display, comma: bool) -> Result<Vec<Span>> {
    let mut out = Vec::new();
    for s in raw_spans(body, comma) {
        if s.kind != Kind::Name && !matches!(body.as_bytes().get(s.range.end), Some(b'"' | b'\'')) {
            bail!("{}", trf!("正文里 0x{:X} 起的引号到结尾都没有闭合", "the quote at 0x{:X} in the body is never closed", s.range.start));
        }
        match s.kind {
            Kind::Str => {
                let Some((num, k, first)) = command_arg(&body[s.context.clone()]) else { continue };
                if display.shows(num, k, &first) && !body[s.range.clone()].is_empty() {
                    out.push(s);
                }
            }
            _ => out.push(s),
        }
    }
    Ok(out)
}

/// 导出一个脚本正文的翻译文本。没有可翻译的段时返回 `None`。
pub fn export_text(body: &str, found: &[Span], title: &str) -> Option<String> {
    if found.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "//! {}", trf!("vnab 翻译文本：{title}", "vnab translation text: {title}"));
    let _ = writeln!(
        out,
        "//! {}",
        tr!("◇ 行是原文，只改 ◆ 行；// 开头的是注释", "◇ lines are the original, edit the ◆ lines only; lines starting with // are comments")
    );
    for (n, s) in found.iter().enumerate() {
        out.push('\n');
        if s.kind == Kind::Str {
            let ctx = body[s.context.clone()].trim();
            if !ctx.is_empty() {
                let _ = writeln!(out, "//! {ctx}");
            }
        }
        let text = &body[s.range.clone()];
        let _ = writeln!(out, "◇{n:08}◇{}◇{text}", s.kind.tag());
        let _ = writeln!(out, "◆{n:08}◆{}◆{text}", s.kind.tag());
    }
    Some(out)
}

/// 回注的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// 新的正文。
    pub body: String,
    /// 脚本里一共多少条。
    pub total: usize,
    /// 和原文不同的条数。
    pub changed: usize,
}

/// 译文里的句中代码：原文里原样有的照抄可以；新加的只能是引擎认的（逆向笔记 §5.1、§9.7）：`(` 之后读到 `)`，不分大小写是 e r h，或 c= s= f= y= 开头。
fn check_codes(id: usize, value: &str, old: &str) -> Result<()> {
    let mut rest = value;
    while let Some(at) = rest.find('(') {
        let after = &rest[at + 1..];
        let Some(close) = after.find(')') else {
            bail!("{}", trf!("编号 {id:08}：句中代码的 ( 没有闭合", "id {id:08}: an inline code ( is not closed"));
        };
        let code = after[..close].to_ascii_lowercase();
        let ok = old.contains(&format!("({})", &after[..close]))
            || matches!(code.as_str(), "e" | "r" | "h")
            || ["c=", "s=", "f=", "y="].iter().any(|p| code.starts_with(p));
        ensure!(
            ok,
            "{}",
            trf!(
                "编号 {id:08}：({}) 不是引擎认的句中代码（半角 ( 是代码的开头，要用括号本身就换成全角的（ ）",
                "id {id:08}: ({}) is not an inline code the engine knows (a half-width ( starts a code; use a full-width （ for the bracket itself)",
                &after[..close]
            )
        );
        rest = &after[close + 1..];
    }
    Ok(())
}

/// 把翻译文本回注进正文。编号、种类、◇ 行的原文必须和 `found` 匹配。`comma`：g1 一代（名字里不能有逗号）。
pub fn import_text(body: &str, found: &[Span], text: &str, comma: bool) -> Result<Imported> {
    let mut new: Vec<Option<String>> = vec![None; found.len()];
    for (id, kind, value) in vnab_kit::pairs::sources(text)? {
        let Some(span) = found.get(id) else {
            bail!(
                "{}",
                trf!(
                    "◇ 行编号 {id:08} 超出范围（脚本里只有 {}）",
                    "◇ id {id:08} is out of range (the script has {})",
                    crate::cmd::counted(found.len(), "条", "entries")
                )
            );
        };
        ensure!(
            kind == span.kind.tag() && value == body[span.range.clone()],
            "{}",
            trf!(
                "编号 {id:08}：◇ 行的原文和脚本里的不一样（文本是旧的、或脚本变了：重新导出）",
                "id {id:08}: the ◇ line differs from the script (an old text, or the script changed: export again)"
            )
        );
    }
    for (id, kind, value) in vnab_kit::pairs::parse(text)? {
        let Some(span) = found.get(id) else {
            bail!(
                "{}",
                trf!(
                    "编号 {id:08} 超出范围（脚本里只有 {}）",
                    "id {id:08} is out of range (the script has {})",
                    crate::cmd::counted(found.len(), "条", "entries")
                )
            );
        };
        let tag = span.kind.tag();
        if kind != tag {
            bail!(
                "{}",
                trf!(
                    "编号 {id:08}：文本里写的是 {kind}，脚本里这一条是 {tag}（文本和脚本不匹配）",
                    "id {id:08}: the text says {kind} but the script has {tag} here (text and script do not match)"
                )
            );
        }
        let old = &body[span.range.clone()];
        // `#:变量` 的说话人：名字是运行时从变量里取的（比如玩家起的名字），这里改不了。
        if span.kind == Kind::Name && old.starts_with(':') {
            ensure!(
                value == old,
                "{}",
                trf!(
                    "编号 {id:08}：说话人 {old} 是变量（名字在运行时从它取），不能改；要改显示的名字，去改给这个变量赋值的那条 str",
                    "id {id:08}: the speaker {old} is a variable (the name is read from it at run time) and cannot be changed; edit the str that assigns this variable"
                )
            );
            continue;
        }
        // 这一段是用哪种引号括的（说话人没有引号）。
        let quote = body[..span.range.start].chars().next_back().filter(|c| matches!(c, '"' | '\'') && span.kind != Kind::Name);
        if let Some(q) = quote.filter(|q| value.contains(*q)) {
            bail!("{}", trf!("编号 {id:08}：译文里不能有 {q}（字符串到它就结束了）", "id {id:08}: the text must not contain {q} (it ends the string)"));
        }
        if span.kind == Kind::Name {
            let bad = value.is_empty() || value.starts_with(':') || value.contains(['=', '\r', '\n']) || comma && value.contains(',');
            ensure!(
                !bad,
                "{}",
                trf!(
                    "编号 {id:08}：名字不能为空，不能以 : 开头，不能有 ={}",
                    "id {id:08}: a name must not be empty, start with : or contain ={}",
                    if comma { tr!("、,（这一代引擎名字在逗号处结束）", " or , (this engine ends the name at a comma)") } else { "" }
                )
            );
        }
        // 引擎跳过一个块时是逐字节数花括号的，不看引号：译文里多出半角 { } 会把流程弄乱。
        for brace in ['{', '}'] {
            ensure!(
                value.matches(brace).count() == old.matches(brace).count(),
                "{}",
                trf!(
                    "编号 {id:08}：译文里半角 {brace} 的个数和原文不一样（引擎数花括号时不看引号）",
                    "id {id:08}: the number of half-width {brace} differs from the original (the engine counts braces even inside quotes)"
                )
            );
        }
        if span.kind == Kind::Msg {
            let have: HashSet<String> = expanded_vars(old).into_iter().collect();
            if let Some(v) = expanded_vars(&value).into_iter().find(|v| !have.contains(v)) {
                bail!(
                    "{}",
                    trf!(
                        "编号 {id:08}：译文里的 {v} 会被引擎当变量展开，原文里没有这个变量；要用半角 _ @ : 本身就换成全角的",
                        "id {id:08}: the engine expands {v} in the text as a variable the original does not use; use full-width characters for _ @ :"
                    )
                );
            }
            check_codes(id, &value, old)?;
            ensure!(
                value.matches('<').count() <= old.matches('<').count(),
                "{}",
                trf!(
                    "编号 {id:08}：半角 < 比原文多（新一代引擎把 <…> 当原样段）",
                    "id {id:08}: more half-width < than the original (newer engines read <…> as a raw segment)"
                )
            );
        }
        new[id] = Some(value);
    }
    let mut out = String::with_capacity(body.len() + 256);
    let (mut at, mut changed) = (0, 0);
    for (span, value) in found.iter().zip(&new) {
        out.push_str(&body[at..span.range.start]);
        let old = &body[span.range.clone()];
        match value {
            Some(v) if v != old => {
                out.push_str(v);
                changed += 1;
            }
            _ => out.push_str(old),
        }
        at = span.range.end;
    }
    out.push_str(&body[at..]);
    Ok(Imported { body: out, total: found.len(), changed })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "$sc01\n52(\"_GRPName\",\"black\")42(\"DrawBG\",\"00Draw.dat\")#絵夢,35=w0001\r\n&1\"「あ(e)い」\"&2\"地の文\"#:NameSuffix\r\n&3\"「う」\"52(\"_SelStr0\",\"助ける\")71(0,_SelStr0,\"\",1)47(\"序章\")\r\n#猫\r\n&4\"にゃ\"\r\n";

    fn found(body: &str, comma: bool) -> Vec<Span> {
        spans(body, &Display::of([body], comma), comma).unwrap()
    }

    #[test]
    fn finds_spans() {
        let got: Vec<(Kind, &str)> = found(BODY, true).iter().map(|s| (s.kind, &BODY[s.range.clone()])).collect();
        assert_eq!(
            got,
            [
                (Kind::Name, "絵夢"),
                (Kind::Msg, "「あ(e)い」"),
                (Kind::Msg, "地の文"),
                (Kind::Name, ":NameSuffix"),
                (Kind::Msg, "「う」"),
                (Kind::Str, "助ける"),
                (Kind::Str, "序章"),
                (Kind::Name, "猫"),
                (Kind::Msg, "にゃ"),
            ]
        );
        // 不是 g1：名字到 = 为止，逗号是名字的一部分。
        assert_eq!(&BODY[found(BODY, false)[0].range.clone()], "絵夢,35");
        let ctx: Vec<&str> = found(BODY, true).iter().filter(|s| s.kind == Kind::Str).map(|s| &BODY[s.context.clone()]).collect();
        assert_eq!(ctx, ["52(\"_SelStr0\",", "47("]);
    }

    /// 显示用的变量沿赋值往回追；文件名之类的字符串不列，纯 ASCII 的显示文字也列。
    #[test]
    fn display_flow() {
        let body = "59(\"_t\",\"%s回\",_n,0,0,0,0)52(\"_n\",\"第一\")52(\"_x\",\"背景\")0(_x,1)&1\"_t\"143(\"Yes\")";
        let got: Vec<&str> = found(body, false).iter().filter(|s| s.kind == Kind::Str).map(|s| &body[s.range.clone()]).collect();
        assert_eq!(got, ["%s回", "第一", "Yes"]);
    }

    #[test]
    fn export_import_roundtrip() {
        let f = found(BODY, true);
        let text = export_text(BODY, &f, "t").unwrap();
        assert!(text.starts_with("//! ") && text.contains("\n//! 47(\n"), "{text}");
        let same = import_text(BODY, &f, &text, true).unwrap();
        assert_eq!((same.body.as_str(), same.total, same.changed), (BODY, 9, 0));
        let edited = text.replace("◆00000000◆name◆絵夢", "◆00000000◆name◆绘梦").replace("◆00000005◆str◆助ける", "◆00000005◆str◆救它，然后回家");
        let got = import_text(BODY, &f, &edited, true).unwrap();
        assert_eq!(got.changed, 2);
        assert!(got.body.contains("#绘梦,35=w0001\r\n") && got.body.contains("52(\"_SelStr0\",\"救它，然后回家\")71("));
        // 只留一条 ◆ 也行，其余保持原文。
        let one = import_text(BODY, &f, "◆8◆msg◆喵", true).unwrap();
        assert_eq!(one.body, BODY.replace("にゃ", "喵"));
        // 变量说话人：不改可以，改了报错。
        assert!(import_text(BODY, &f, "◆3◆name◆:NameSuffix", true).is_ok());
        assert!(import_text(BODY, &f, "◆3◆name◆大地", true).is_err());
        // ◇ 行的原文对不上（旧文本）：报错。
        assert!(import_text(BODY, &f, &text.replace("◇00000002◇msg◇地の文", "◇00000002◇msg◇別"), true).is_err());
    }

    #[test]
    fn rejects_bad_text() {
        let f = found(BODY, true);
        let bad = |t: &str| import_text(BODY, &f, t, true).is_err();
        assert!(bad("◆00000001◆msg◆a\"b"));
        assert!(bad("◆00000000◆name◆a=b"));
        assert!(bad("◆00000000◆name◆a,5"));
        assert!(bad("◆00000000◆msg◆x"));
        assert!(bad("◆00000099◆msg◆x"));
        assert!(bad("◆00000001◆msg◆a}b"));
        // 原文没有的变量、不认识的句中代码、多出来的 <：报错；认识的代码可以加。
        assert!(bad("◆00000001◆msg◆「あ(e)い」_x"));
        assert!(bad("◆00000001◆msg◆「(笑)」"));
        assert!(bad("◆00000001◆msg◆<x"));
        assert!(!bad("◆00000001◆msg◆「い(e)う(e)え」"));
        // 不是 g1 时名字里可以有逗号。
        let f2 = found(BODY, false);
        assert!(import_text(BODY, &f2, "◆00000000◆name◆A,B", false).is_ok());
    }

    /// 引擎认的其它写法：`!` 也是说话人行、正文可以用单引号、注释行不看；引号没闭合报错。
    #[test]
    fn engine_forms() {
        let body = "!絵夢=w1,3,4\r\n&1'「あ\"い」'#A=w2\r\n/ 47(\"注释\")\r\n~回想\r\n&2\"x\"\r\n";
        let got: Vec<(Kind, &str)> = found(body, false).iter().map(|s| (s.kind, &body[s.range.clone()])).collect();
        assert_eq!(got, [(Kind::Name, "絵夢"), (Kind::Msg, "「あ\"い」"), (Kind::Name, "A"), (Kind::Msg, "x")]);
        let f = found(body, false);
        assert!(import_text(body, &f, "◆00000001◆msg◆a\"b", false).is_ok());
        assert!(import_text(body, &f, "◆00000001◆msg◆a'b", false).is_err());
        assert!(spans("&1\"abc", &Display::default(), false).is_err());
    }

    /// 样本：每个脚本导出再原样回注，正文不变；统计条数和没列的非 ASCII 参数字符串（核对显示用的判定没漏）。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_roundtrip() {
        use crate::text;
        let (mut scripts, mut total, mut skipped) = (0, [0usize; 3], 0usize);
        for root in crate::samples::games() {
            let game = crate::game::Game::open(Some(root.clone()), None, None).unwrap();
            let cp = game.auto_codepage().unwrap_or_else(|e| panic!("{}: {e:#}", root.display()));
            let comma = game.profile.comma_speaker;
            let sources = crate::port::scripts(&game, &vnab_core::Task::silent()).unwrap();
            let bodies: Vec<String> = sources.iter().map(|s| text::decode(&s.script.body, cp)).collect();
            let display = Display::of(bodies.iter().map(String::as_str), comma);
            for (s, body) in sources.iter().zip(&bodies) {
                let f = spans(body, &display, comma).unwrap_or_else(|e| panic!("{}: {e:#}", s.origin));
                skipped += raw_spans(body, comma).iter().filter(|r| r.kind == Kind::Str && !body[r.range.clone()].is_ascii() && !f.contains(r)).count();
                let Some(txt) = export_text(body, &f, "x") else { continue };
                let back = import_text(body, &f, &txt, comma).unwrap();
                assert_eq!((back.body.as_str(), back.changed), (body.as_str(), 0), "{}", s.origin);
                scripts += 1;
                for sp in &f {
                    total[sp.kind as usize] += 1;
                }
            }
        }
        println!("scripts with text: {scripts}; name {} msg {} str {}; 没列的非 ASCII 参数字符串 {skipped}", total[0], total[1], total[2]);
        assert!(scripts > 0);
    }
}
