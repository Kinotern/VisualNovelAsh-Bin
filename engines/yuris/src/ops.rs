//! 成员级的操作：按内容认种类、脚本 / 数据表导出成文本、文本编回（连同标签表的更新）。命令行和浏览后端共用。

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use vnab_core::encoding::Codepage;

use crate::asm::{self, Env};
use crate::assets::{self, Assets};
use crate::eris;
use crate::flow::{Class, Flow};
use crate::game::Scripts;
use crate::images;
use crate::msg;
use crate::script::{self, Script};
use crate::tables::{self, Label, Table};

/// 内容的种类（只看内容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 脚本（YSTB）。
    Script,
    /// 数据表（YSCM、YSLB……）。
    Table,
    Image(images::Format),
    Ogg,
    Wav,
    /// 影片（FFmpeg 认的容器）。
    Video,
    /// YSMV 影片。
    Ymv,
    /// 存档。
    Save,
    Other,
}

/// 按开头几十个字节认种类。
pub fn detect(h: &[u8]) -> Kind {
    const ASF: [u8; 16] = [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C];
    if script::is_ystb(h) {
        Kind::Script
    } else if tables::describe(h).is_some() {
        Kind::Table
    } else if let Some(f) = images::detect(h) {
        Kind::Image(f)
    } else if h.starts_with(b"OggS") && vnab_core::media::is_ogg_video(h) {
        Kind::Video
    } else if h.starts_with(b"OggS") {
        Kind::Ogg
    } else if h.starts_with(b"RIFF") && h.get(8..12) == Some(b"WAVE") {
        Kind::Wav
    } else if crate::save::is_save(h) {
        Kind::Save
    } else if h.starts_with(crate::movies::MAGIC) {
        Kind::Ymv
    } else if (h.starts_with(b"RIFF") && h.get(8..12) == Some(b"AVI "))
        || h.starts_with(&[0, 0, 1, 0xBA])
        || h.starts_with(&[0, 0, 1, 0xB3])
        || h.starts_with(&ASF)
        || h.get(4..8) == Some(b"ftyp")
        || h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || h.starts_with(b"FLV\x01")
    {
        Kind::Video
    } else {
        Kind::Other
    }
}

/// 每条调用指令里的资源名 → 资源在哪（写在行尾的注释）：只写看得出传给了框架的哪个接口的。
pub fn notes(s: &Script, scripts: &Scripts, assets: &Assets) -> Result<HashMap<usize, String>> {
    let mut out = HashMap::new();
    let mut local_cache = eris::TargetCache::new();
    for (n, i, _, args) in s.each() {
        let Some(c) = eris::call(s, &scripts.commands, i.op, args, scripts.cp)? else { continue };
        let found: Vec<String> = scripts
            .eris
            .uses_with_lookup(assets, &scripts.flow, &c, |label, param| {
                if let Some(hit) = local_cache.get(label).and_then(|m| m.get(&param)) {
                    return hit.clone();
                }
                let list = scripts.api_targets(label, param);
                local_cache.entry(label.to_owned()).or_default().insert(param, list.clone());
                list
            })
            .into_iter()
            .filter_map(|u| u.2)
            .map(|f| f.path)
            .collect();
        if !found.is_empty() {
            out.insert(n, format!("→ {}", found.join(", ")));
        }
    }
    Ok(out)
}

/// 一个脚本 / 表的可编辑文本（严格往返校验），`with_notes` 时写上资源出处。
pub fn to_text(path: &str, bytes: &[u8], scripts: &Scripts, assets: &Assets, with_notes: bool) -> Result<String> {
    let cp = scripts.cp;
    if !script::is_ystb(bytes) {
        let text = Table::parse(bytes, cp)?.to_text(cp);
        ensure!(Table::compile(&text, None)? == bytes, "{}", tr!("这张表的文本形式读不回原样", "the text form of this table does not read back identically"));
        return Ok(text);
    }
    let s = Script::parse(bytes, scripts.key)?;
    let id = script_id(path)?;
    let env = Env {
        labels: scripts.labels_of(id),
        source: scripts.source(id).to_owned(),
        notes: if with_notes { notes(&s, scripts, assets)? } else { HashMap::new() },
        ..Env::new(&scripts.commands)
    };
    Ok(crate::chars::fold_text(&asm::disassemble(&s, cp, &env)?, scripts.chars))
}

/// 只读快速预览 / 搜索用文本（跳过 `Table::compile` 与 `asm::assemble` / `expr::from_text` 往返核对）。
pub fn to_text_preview(path: &str, bytes: &[u8], scripts: &Scripts, assets: &Assets, with_notes: bool) -> Result<String> {
    let cp = scripts.cp;
    if !script::is_ystb(bytes) {
        return Ok(Table::parse(bytes, cp)?.to_text(cp));
    }
    let s = Script::parse(bytes, scripts.key)?;
    let id = script_id(path)?;
    let env = Env {
        labels: scripts.labels_of(id),
        source: scripts.source(id).to_owned(),
        notes: if with_notes { notes(&s, scripts, assets)? } else { HashMap::new() },
        ..Env::new(&scripts.commands)
    };
    Ok(crate::chars::fold_text(&asm::disassemble_fast(&s, cp, &env), scripts.chars))
}

/// 脚本的编号：引擎只按 `ysbin\yst%05d.ybn` 读脚本。
pub fn script_id(path: &str) -> Result<u32> {
    assets::script_id(path).with_context(|| {
        trf!(
            "{path} 是脚本，名字却不是 ysbin\\yst00000.ybn 这样的，引擎不会读它",
            "{path} is a script but not named like ysbin\\yst00000.ybn, so the engine never reads it"
        )
    })
}

/// 单个脚本 / 表文本编回的中间结果（无共享可变状态，可由调用方并行汇编）。
pub struct AssembledItem {
    pub path: String,
    pub done: Option<Vec<u8>>,
    pub pending_script: Option<(u32, Script)>,
    /// 相对原标签表发生位移时的 `(脚本编号, 新标签表)`。
    pub moved_labels: Option<(u32, Vec<(String, u32)>)>,
    /// 已校验通过的全部标签（用于单文件增量回封时同步更新或回退 `ysl.ybn`）。
    pub all_labels: Option<(u32, Vec<(String, u32)>)>,
}

/// 校验脚本文本里的标签与标签表是否同名同数；返回 `(排序后的标签列表, 是否发生位移)`。
fn check_labels(id: u32, path: &str, mut got: Vec<(String, u32)>, scripts: &Scripts) -> Result<(Vec<(String, u32)>, bool)> {
    let mut want: Vec<(String, u32)> = scripts.labels_of(id).into_iter().map(|(i, n)| (n, i)).collect();
    want.sort();
    got.sort();
    if want == got {
        return Ok((got, false));
    }
    ensure!(
        want.len() == got.len() && want.iter().zip(&got).all(|(a, b)| a.0 == b.0),
        "{}",
        trf!(
            "{path}：LABEL 行和标签表不匹配（标签只能跟着指令移动，不能增删、改名）",
            "{path}: the LABEL lines do not match the label table (labels can move with their instructions but not be added, removed or renamed)"
        )
    );
    Ok((got, true))
}

/// 无共享可变状态地编回单个脚本或数据表，便于并发执行。
pub fn assemble_one(path: &str, old: &[u8], text: &str, scripts: &Scripts, write: Option<Codepage>) -> Result<AssembledItem> {
    if !script::is_ystb(old) {
        return Ok(AssembledItem {
            path: path.to_owned(),
            done: Some(Table::compile(text, write)?),
            pending_script: None,
            moved_labels: None,
            all_labels: None,
        });
    }
    let a = asm::assemble(text, &scripts.commands)?;
    ensure!(
        a.encoding == scripts.cp,
        "{}",
        trf!("文本是 {} 的，别的文本是 {}，要一样", "the text is {} but the others are {}; they must agree", a.encoding.name(), scripts.cp.name())
    );
    let id = script_id(path)?;
    let (labels, moved) = check_labels(id, path, a.labels, scripts)?;
    let moved_labels = moved.then(|| (id, labels.clone()));
    let all_labels = Some((id, labels));
    let (done, pending_script) = match write.filter(|w| *w != scripts.cp) {
        Some(_) => (None, Some((id, a.script))),
        None => (Some(a.script.build(scripts.key)?), None),
    };
    Ok(AssembledItem { path: path.to_owned(), done, pending_script, moved_labels, all_labels })
}

/// 把单个脚本的最新标签位置写进 `ysl.ybn` 字节流。
pub fn patch_ysl(ysl_bytes: &[u8], id: u32, labels_for_id: &[(String, u32)], cp: Codepage) -> Result<Vec<u8>> {
    let Table::Labels { version, mut labels } = Table::parse(ysl_bytes, cp)? else {
        anyhow::bail!("{}", tr!("ysl.ybn 不是标签表", "ysl.ybn is not a label table"));
    };
    let mut updates = BTreeMap::new();
    updates.insert(id, labels_for_id.to_vec());
    move_all_labels(&mut labels, &updates)?;
    Table::Labels { version, labels }.build(cp)
}

/// 编回一批成员的结果。
#[derive(Debug, Default)]
pub struct Rebuilt {
    /// 成员路径 → 新内容（处理过的都有，没变的也在）。
    pub done: BTreeMap<String, Vec<u8>>,
    /// 各脚本的标签新位置。
    labels: BTreeMap<u32, Vec<(String, u32)>>,
    /// 还要换编码的脚本：编号 → (路径, 脚本)。
    scripts: BTreeMap<u32, (String, Script)>,
}

impl Rebuilt {
    /// 合并由 [`assemble_one`] 产生的单项编回结果。
    pub fn push_assembled(&mut self, item: AssembledItem) {
        if let Some((id, labels)) = item.moved_labels {
            self.labels.insert(id, labels);
        }
        if let Some((id, script)) = item.pending_script {
            self.scripts.insert(id, (item.path, script));
        } else if let Some(bytes) = item.done {
            self.done.insert(item.path, bytes);
        }
    }

    /// 一个脚本 / 表的文本编回。`write` 是写回编码；脚本要等全部读进来（[`Rebuilt::convert`]）才换。
    pub fn text(&mut self, path: &str, old: &[u8], text: &str, scripts: &Scripts, write: Option<Codepage>) -> Result<()> {
        self.push_assembled(assemble_one(path, old, text, scripts, write)?);
        Ok(())
    }

    /// 等着换编码的脚本一起换：字符串的去向要看全部脚本（改过的用改过的）。
    pub fn convert(&mut self, scripts: &Scripts, write: Option<Codepage>) -> Result<()> {
        let Some(to) = write.filter(|_| !self.scripts.is_empty()) else { return Ok(()) };
        let list: Vec<(u32, &Script)> = scripts.scripts.iter().map(|(id, s)| (*id, self.scripts.get(id).map_or(s, |x| &x.1))).collect();
        let mut labels = scripts.labels.clone();
        move_all_labels(&mut labels, &self.labels)?;
        let flow = Flow::build(&list, &scripts.commands, &labels, scripts.version, scripts.cp)?;
        let pending: Vec<(u32, String, Script)> = std::mem::take(&mut self.scripts).into_iter().map(|(id, (p, s))| (id, p, s)).collect();
        let built: Vec<(String, Vec<u8>)> = pending
            .into_par_iter()
            .map(|(id, path, s)| {
                let new = asm::recode(&s, &scripts.commands, scripts.cp, to, &|a, m| flow.class(id, a, m) == Class::Text).with_context(|| path.clone())?;
                Ok((path, new.build(scripts.key)?))
            })
            .collect::<Result<_>>()?;
        for (path, bytes) in built {
            self.done.insert(path, bytes);
        }
        Ok(())
    }

    /// 一个脚本的译文回注；返回改了几条。
    pub fn message(&mut self, path: &str, old: &[u8], text: &str, scripts: &Scripts, write: Option<Codepage>) -> Result<usize> {
        let s = Script::parse(old, scripts.key)?;
        let id = script_id(path)?;
        let r = msg::import(&s, &scripts.message(id), &scripts.labels_of(id), text, write)?;
        let (labels, moved) = check_labels(id, path, r.assembled.labels, scripts)?;
        if moved {
            self.labels.insert(id, labels);
        }
        self.done.insert(path.to_owned(), r.assembled.script.build(scripts.key)?);
        Ok(r.changed)
    }

    /// 脚本里的标签移动了：更新标签表（`ysl.ybn`）。`ysl` 是封包里的标签表；已经有改过的就在它上面改。
    pub fn finish(mut self, ysl_path: &str, ysl: Option<&[u8]>, cp: Codepage) -> Result<BTreeMap<String, Vec<u8>>> {
        if self.labels.is_empty() {
            return Ok(self.done);
        }
        let old = self.done.get(ysl_path).map(Vec::as_slice).or(ysl);
        let old = old.context(tr!("标签移动了，但这个封包里没有 ysl.ybn", "labels moved but this archive has no ysl.ybn"))?;
        let Table::Labels { version, mut labels } = Table::parse(old, cp)? else {
            anyhow::bail!("{}", tr!("ysl.ybn 不是标签表", "ysl.ybn is not a label table"));
        };
        move_all_labels(&mut labels, &self.labels)?;
        let new = Table::Labels { version, labels }.build(cp)?;
        self.done.insert(ysl_path.to_owned(), new);
        Ok(self.done)
    }
}

/// 批量把多个脚本的标签挪到新位置（单次 O(L) 线性扫描；标签名整个游戏里不重复）。
fn move_all_labels(labels: &mut [Label], updates: &BTreeMap<u32, Vec<(String, u32)>>) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let total_expected: usize = updates.values().map(Vec::len).sum();
    let mut pending: HashMap<(u32, &str), Option<u32>> = HashMap::with_capacity(total_expected);
    for (&id, list) in updates {
        for (name, at) in list {
            pending.insert((id, name.as_str()), Some(*at));
        }
    }
    let mut counts: HashMap<u32, usize> = HashMap::with_capacity(updates.len());
    for l in labels.iter_mut() {
        let sid = u32::from(l.script);
        if !updates.contains_key(&sid) {
            continue;
        }
        *counts.entry(sid).or_insert(0) += 1;
        if let Some(slot) = pending.get_mut(&(sid, l.name.as_str()))
            && let Some(at) = slot.take()
        {
            l.instruction = at;
        }
    }
    for (&id, list) in updates {
        let count = counts.get(&id).copied().unwrap_or(0);
        ensure!(count == list.len(), "{}", tr!("标签个数变了", "the number of labels changed"));
        for (name, _) in list {
            if pending.get(&(id, name.as_str())).is_some_and(Option::is_some) {
                anyhow::bail!("{}", trf!("标签表里没有 {name}", "the label table has no {name}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{Game, tests::make};

    #[test]
    fn texts_and_labels() {
        let t = make("ops");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let (s, arc) = (g.scripts(None).unwrap(), g.archive(1).unwrap().clone());
        assert_eq!(arc.name(), "ysbin.ypf");
        let text = |n: &str, notes| {
            let b = arc.read(arc.index.find(n).unwrap()).unwrap();
            (to_text(n, &b, &s, &g.assets, notes).unwrap(), b)
        };
        let name = "ysbin\\yst00002.ybn";
        let (scene, old) = text(name, true);
        assert!(scene.contains("PINT5:i=-1  ; → voice\\03_yur\\yur_1.wav"), "{scene}");
        assert!(scene.contains("; → cg\\st\\l\\ch_a\\a_l_b_01_a.png") && scene.contains("LABEL SCENE") && scene.starts_with(";! data\\scr\\scene.txt"));
        // 不改：没有变化。
        let mut r = Rebuilt::default();
        r.text(name, &old, &scene, &s, None).unwrap();
        assert_eq!(r.done[name], old);
        // 在标签前面插一条：标签表跟着改。
        let ysl = arc.read(arc.index.find("ysbin\\ysl.ybn").unwrap()).unwrap();
        let moved = scene.replace("LABEL SCENE", "    0  WORD| 追加\nLABEL SCENE");
        let mut r = Rebuilt::default();
        r.text(name, &old, &moved, &s, None).unwrap();
        let out = r.finish("ysbin\\ysl.ybn", Some(&ysl), s.cp).unwrap();
        assert_eq!(out.len(), 2);
        let Table::Labels { labels, .. } = Table::parse(&out["ysbin\\ysl.ybn"], s.cp).unwrap() else { panic!() };
        assert_eq!(labels.iter().find(|l| l.name == "SCENE").unwrap().instruction, 1);
        // 换编码：正文、对话框换，文件名、标签不动。
        let mut r = Rebuilt::default();
        r.text(name, &old, &moved, &s, Some(Codepage::Gbk)).unwrap();
        assert!(r.done.is_empty());
        r.convert(&s, Some(Codepage::Gbk)).unwrap();
        let new = Script::parse(&r.done[name], s.key).unwrap();
        let t = asm::disassemble(&new, Codepage::Gbk, &Env::new(&s.commands)).unwrap();
        assert!(t.contains("WORD| 追加") && t.contains("終了しますか") && !t.contains("朝"), "{t}");
        // 删标签、改标签、一个标签都没有：不行。
        for new in [scene.replace("LABEL SCENE", "LABEL OTHER"), scene.replace("LABEL SCENE\n", "")] {
            assert!(Rebuilt::default().text(name, &old, &new, &s, None).is_err());
        }
        // 名字不是引擎读的、编码和别的文本不一样的。
        assert!(Rebuilt::default().text("ysbin\\x.ybn", &old, &scene, &s, None).is_err());
        assert!(Rebuilt::default().text(name, &old, &scene.replace(".encoding cp932", ".encoding gbk"), &s, None).is_err());
        // 表。
        let (cfg, old) = text("ysbin\\yscfg.ybn", false);
        let mut r = Rebuilt::default();
        r.text("ysbin\\yscfg.ybn", &old, &cfg.replace("width = 640", "width = 800"), &s, None).unwrap();
        assert_ne!(r.finish("ysbin\\ysl.ybn", None, s.cp).unwrap()["ysbin\\yscfg.ybn"], old);
    }

    #[test]
    fn kinds_by_content() {
        assert_eq!(detect(b"YSTB...."), Kind::Script);
        assert_eq!(detect(b"YSCF...."), Kind::Table);
        assert_eq!(detect(b"\x89PNG\r\n\x1a\n"), Kind::Image(images::Format::Png));
        assert_eq!(detect(b"RIFF\0\0\0\0WEBPVP8L"), Kind::Image(images::Format::Webp));
        assert_eq!(detect(b"YSMV"), Kind::Ymv);
        assert_eq!(detect(&[0, 0, 1, 0xBA]), Kind::Video);
        let mut ogv = vec![0u8; 40];
        ogv[..4].copy_from_slice(b"OggS");
        ogv[26] = 1;
        ogv[27] = 7;
        ogv[28..35].copy_from_slice(b"\x80theora");
        assert_eq!(detect(&ogv), Kind::Video);
        assert_eq!(detect(b"hello"), Kind::Other);
    }
}
