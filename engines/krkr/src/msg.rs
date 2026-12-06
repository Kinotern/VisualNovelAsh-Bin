//! 翻译文本（◇◆ 双行）：KAG 剧本（`.ks`，见 [`crate::ks`]）和编译后的剧本（`.scn`，见 [`crate::scn`]）同一种格式。
//!
//! 每条两行：`◇编号◇种类◇原文`、`◆编号◆种类◆译文`。种类：`name` 说话人、`disp` 单独写的显示名、`msg` 正文、
//! `select` 选项、`title` 标题、`str` 其他给人看的参数。正文里的控制符（`[r]`、`\n`、`%150;` 等）是引擎自己的写法，原样留着；真正的换行字符写成 `{\x0A}`、`{\x0D}`。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::Codepage;

use crate::kag::World;
use crate::psb::{Psb, Step};
use crate::{ks, ops, scn, text};

/// 一份剧本。
pub enum Source {
    Ks { text: text::Text, entries: Vec<ks::Entry> },
    Scn { psb: Box<Psb>, entries: Vec<scn::Entry> },
}

/// 一条要翻译的文字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: &'static str,
    pub text: String,
    /// 给翻译看的说明（注释）。
    pub note: String,
    /// 写得回去吗（宏的名字写不回去）。
    pub editable: bool,
}

fn show(s: &str) -> String {
    s.replace('\r', "{\\x0D}").replace('\n', "{\\x0A}")
}

fn read(s: &str) -> String {
    s.replace("{\\x0D}", "\r").replace("{\\x0A}", "\n")
}

impl Source {
    /// 认得的剧本；不是剧本的是 None。`.ks` 按名字认，`.scn` 按内容认。
    pub fn open(name: &str, bytes: &[u8], read: Option<Codepage>, world: &dyn Fn() -> Result<Arc<World>>) -> Result<Option<Self>> {
        Ok(match ops::detect_member(name, bytes) {
            ops::Kind::Psb => {
                let psb = Psb::parse(bytes)?;
                if !scn::is_scn(&psb) {
                    return Ok(None);
                }
                let entries = scn::entries(&psb)?;
                Some(Source::Scn { psb: Box::new(psb), entries })
            }
            ops::Kind::Text if crate::game::ext_of(name) == "ks" => {
                let text = text::decode(bytes, read)?;
                let entries = ks::entries(&text.text, &*world()?)?;
                Some(Source::Ks { text, entries })
            }
            _ => None,
        })
    }

    pub fn lines(&self) -> Vec<Line> {
        match self {
            Source::Ks { entries, .. } => {
                entries.iter().map(|e| Line { kind: e.kind.tag(), text: show(&e.text), note: String::new(), editable: e.span.is_some() }).collect()
            }
            Source::Scn { entries, .. } => entries
                .iter()
                .map(|e| {
                    let kind = match e.kind {
                        scn::Kind::Name => "name",
                        scn::Kind::Disp => "disp",
                        scn::Kind::Msg => "msg",
                        scn::Kind::Select => "select",
                        scn::Kind::Title => "title",
                    };
                    let mut note = String::new();
                    if e.lang > 0 {
                        let _ = write!(note, "lang {}", e.lang);
                    }
                    if !e.voice.is_empty() {
                        let _ = write!(note, "{}{}", if note.is_empty() { "" } else { "  " }, e.voice.join(" "));
                    }
                    Line { kind, text: show(&e.text), note, editable: true }
                })
                .collect(),
        }
    }

    /// 导出；没有要翻译的返回 None。`name` 写在第一行。
    pub fn export(&self, name: &str) -> Option<String> {
        let lines = self.lines();
        if lines.is_empty() {
            return None;
        }
        let mut o = format!(
            "//! {name}\n//! {}\n",
            tr!("◇ 行是原文，只改 ◆ 行；//! 开头的是程序注释", "◇ lines are the original, edit the ◆ lines only; lines starting with //! are tool comments")
        );
        for (n, l) in lines.iter().enumerate() {
            o.push('\n');
            if !l.note.is_empty() {
                let _ = writeln!(o, "//! {}", l.note);
            }
            if !l.editable {
                let _ = writeln!(o, "//! {}", tr!("宏的名字，译文不会写回", "a macro name, its translation is not written back"));
            }
            let _ = writeln!(o, "◇{n:08}◇{}◇{}", l.kind, l.text);
            let _ = writeln!(o, "◆{n:08}◆{}◆{}", l.kind, l.text);
        }
        Some(o)
    }

    /// 译文写回：返回新内容和改了几条；没改的是 None。
    pub fn import(&self, translated: &str, write: Option<Codepage>) -> Result<Option<(Vec<u8>, usize)>> {
        let lines = self.lines();
        let mut changed: BTreeMap<usize, String> = BTreeMap::new();
        // 严格对号：每条 ◆ 都要有同编号的 ◇，◇ 编号不重复且种类、原文和剧本现在的一样。
        let given_list = vnab_kit::pairs::sources(translated)?;
        let marked = translated.lines().filter(|l| l.trim_start_matches('\u{FEFF}').starts_with('◇')).count();
        ensure!(given_list.len() == marked, "{}", tr!("有写坏的 ◇ 行（应当是 ◇编号◇种类◇原文）", "some ◇ lines are malformed (should be ◇id◇kind◇original)"));
        let mut given: std::collections::HashMap<usize, (String, String)> = std::collections::HashMap::with_capacity(given_list.len());
        for (id, kind, text) in given_list {
            ensure!(given.insert(id, (kind, text)).is_none(), "{}", trf!("编号 {id:08} 的 ◇ 行写了两次", "the ◇ line of id {id:08} appears twice"));
        }
        let mut seen = BTreeMap::new();
        for (id, kind, value) in vnab_kit::pairs::parse(translated)? {
            ensure!(seen.insert(id, ()).is_none(), "{}", trf!("编号 {id:08} 的 ◆ 行写了两次", "the ◆ line of id {id:08} appears twice"));
            let Some(l) = lines.get(id) else {
                bail!(
                    "{}",
                    trf!(
                        "编号 {id:08} 超出范围（剧本里只有 {} 条，重新导出再译）",
                        "id {id:08} is out of range (the script has {} entries; export again)",
                        lines.len()
                    )
                );
            };
            ensure!(kind == l.kind, "{}", trf!("编号 {id:08} 应当是 {}，写的是 {kind}", "id {id:08} is {}, not {kind}", l.kind));
            let Some(g) = given.get(&id) else {
                bail!("{}", trf!("编号 {id:08} 没有 ◇ 原文行", "id {id:08} has no ◇ original line"));
            };
            ensure!(
                g.0 == l.kind && g.1 == l.text,
                "{}",
                trf!(
                    "编号 {id:08} 的原文和剧本里的不一样（剧本改过，重新导出再译）：{} ≠ {}",
                    "the original of id {id:08} differs from the script (it changed; export again): {} ≠ {}",
                    g.1,
                    l.text
                )
            );
            if value == l.text {
                continue;
            }
            ensure!(
                l.editable,
                "{}",
                trf!(
                    "编号 {id:08} 是宏里写死的名字，写不回去（◆ 行请保持原文）：{}",
                    "id {id:08} is a name written in a macro and cannot be written back (keep the ◆ line as the original): {}",
                    l.text
                )
            );
            changed.insert(id, read(&value));
        }
        if changed.is_empty() {
            return Ok(None);
        }
        let n = changed.len();
        let out = match self {
            Source::Ks { text, entries } => {
                let mut list = Vec::new();
                for (id, v) in changed {
                    let span = entries.get(id).and_then(|e| Some((e.span.clone()?, e.source(&v))));
                    list.push(span.with_context(|| trf!("编号 {id:08} 写不回去", "id {id:08} cannot be written back"))?);
                }
                text::encode(&ks::apply(&text.text, &list), text.kind, write)?
            }
            Source::Scn { psb, entries } => {
                let mut map: BTreeMap<Vec<Step>, String> = BTreeMap::new();
                for (id, v) in changed {
                    let e = entries.get(id).with_context(|| trf!("编号 {id:08} 写不回去", "id {id:08} cannot be written back"))?;
                    map.insert(e.path.clone(), v);
                }
                let mut new = psb.as_ref().clone();
                scn::apply(&mut new, &map)?;
                new.build()?
            }
        };
        Ok(Some((out, n)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> Result<Arc<World>> {
        let mut w = World::default();
        w.add_ks("m.ks", "@macro name=nm\n@current layer=message1\n@ch text=%t\n@current layer=message0\n@endmacro\n@macro name=np\n@p\n@endmacro\n@macro name=伊知花\n@nm t=伊知花\n@endmacro\n");
        w.finish()?;
        Ok(Arc::new(w))
    }

    #[test]
    fn ks_round_trip() {
        let text = "@nm t=\"綾\"\r\n「迷惑[r]です」[np]\r\n[伊知花]\r\n[>>]ニャン[<<]\r\n";
        let bytes = [b"\xFF\xFE".to_vec(), crate::io::utf16_bytes(text)].concat();
        let s = Source::open("a/b.KS", &bytes, None, &world).unwrap().unwrap();
        let t = s.export("b.ks").unwrap();
        assert!(t.contains("◇00000000◇name◇綾\n◆00000000◆name◆綾") && t.contains("◇00000001◇msg◇「迷惑[r]です」"), "{t}");
        assert!(s.import(&t, None).unwrap().is_none());
        let new = t.replace("◆msg◆「迷惑[r]です」", "◆msg◆「麻烦[r]吗」");
        let (b, n) = s.import(&new, None).unwrap().unwrap();
        assert_eq!(
            (n, String::from_utf16_lossy(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())),
            (1, format!("\u{FEFF}{}", text.replace("「迷惑[r]です」", "「麻烦[r]吗」")))
        );
        // 宏里写死的名字改了、编号对不上、原文对不上、◇ 行缺了或写坏、◆ 写了两次：都报错。
        assert!(s.import(&t.replace("◆name◆伊知花", "◆name◆无法修改"), None).is_err());
        let renumbered = t.replace("00000002", "00000009");
        let edited = t.replace("◇msg◇「迷惑[r]です」", "◇msg◇「迷惑」");
        let twice = format!("{t}◆00000001◆msg◆x\n");
        let dup_src = format!("{t}◇00000001◇msg◇「迷惑[r]です」\n");
        for bad in [
            renumbered.as_str(),
            &edited,
            &twice,
            &dup_src,
            "◆00000001◆msg◆x",
            "◇0000000x◇msg◇「迷惑[r]です」\n◆00000001◆msg◆x",
            "◆00000099◆msg◆x",
            "◇00000000◇name◇綾\n◆00000000◆msg◆x",
            "◆x◆name◆y",
            "◆00000000",
        ] {
            assert!(s.import(bad, None).is_err(), "{bad}");
        }
        assert!(Source::open("a.tjs", &bytes, None, &world).unwrap().is_none());
    }
}
