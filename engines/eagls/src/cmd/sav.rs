//! `save`：存档（见 [`crate::save`]）解成状态块和缩略图、改完压回去。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};

use vnab_core::Task;
use vnab_core::log::{self, Cat, Group, Line, Table, count};
use vnab_core::workplace::{SAVE_OUT, Text};

use crate::game::{Game, ext_of, file_name};
use crate::save::{Kind, Save, Thumb, kind_of};
use crate::savevars::{self, Area, Layout};
use crate::text::Codepage;
use crate::{fsx, png};

#[derive(Subcommand)]
pub enum SavCmd {
    /// 存档解密、解压，写到 <工作目录>\save\txt\<存档名>\（覆盖；状态块 state.bin、state2.bin；其中的变量、设置、姓名、已读 state.toml、state2.toml；缩略图 thumb.png）
    Export(ExportArg),
    /// 读 <工作目录>\save\wk\<存档名>\（没有的先从 save\txt 复制）里改过的状态块、变量、缩略图压回存档，写到 <工作目录>\save\out\<存档名>
    Import(ImportArg),
}

#[derive(Args)]
pub struct ExportArg {
    /// 存档槽缩略图在状态块里的位置和大小：位置:宽x高（如 0x23E648:128x72）；不写时按状态块的大小查核实过的几版 exe，查不到就不导出缩略图并报错
    #[arg(long, value_name = "位置:宽x高")]
    thumb: Option<String>,
    /// 字符串的读取编码（auto 从游戏里试出来），记进 state.toml 的 encoding，写回也按它
    #[arg(long, value_name = "编码", default_value = "auto")]
    encoding: String,
    /// 只处理这个存档（文件名，不分大小写），可写多次；默认全部
    #[arg(long, value_name = "存档")]
    only: Vec<String>,
}

#[derive(Args)]
pub struct ImportArg {
    /// 存档槽缩略图在状态块里的位置和大小：位置:宽x高（如 0x23E648:128x72）；不写时按状态块的大小查核实过的几版 exe，查不到就不导出缩略图并报错
    #[arg(long, value_name = "位置:宽x高")]
    thumb: Option<String>,
    /// 字符串的写回编码（默认按 state.toml 里的 encoding）
    #[arg(long, value_name = "编码")]
    encoding: Option<String>,
    /// 只处理这个存档（文件名，不分大小写），可写多次；默认全部
    #[arg(long, value_name = "存档")]
    only: Vec<String>,
}

fn number(s: &str) -> Option<usize> {
    let s = s.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => usize::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

pub(crate) fn parse_spec(text: &str) -> Result<Thumb> {
    let parse = || {
        let (o, size) = text.rsplit_once(':')?;
        let (w, h) = size.split_once(['x', 'X', '×'])?;
        let (width, height) = (u32::try_from(number(w)?).ok()?, u32::try_from(number(h)?).ok()?);
        (width > 0 && height > 0 && width <= 4096 && height <= 4096).then_some(Thumb { offset: number(o)?, width, height })
    };
    parse().with_context(|| trf!("--thumb 写成 位置:宽x高（如 0x23E648:128x72），不是 {text}", "--thumb takes OFFSET:WxH (e.g. 0x23E648:128x72), not {text}"))
}

/// 存档槽第一块里的缩略图在哪：命令行写了就用写的，否则按块的大小查（[`Thumb::known`]）。全局存档没有。
pub(crate) fn locate(save: &Save, spec: Option<Thumb>) -> Result<Option<Thumb>> {
    if save.kind() != Kind::Slot {
        return Ok(None);
    }
    let len = save.blocks.first().map_or(0, |b| b.data.len());
    match spec.or_else(|| Thumb::known(len)) {
        Some(t) => Ok(Some(t)),
        None => bail!(
            "{}",
            tr!(
                format!("状态块 0x{len:X} 字节：这一版 exe 的缩略图位置没有核实过，用 --thumb 位置:宽x高 指定（state.bin 照样导出）"),
                format!(
                    "state block of 0x{len:X} {}: the thumbnail position of this exe build is not verified; give it with --thumb OFFSET:WxH (state.bin is still exported)",
                    log::noun(len, "bytes")
                )
            )
        ),
    }
}

/// 第一个状态块（存档槽的缩略图在里面）。
pub(crate) fn first(save: &Save) -> Result<&[u8]> {
    save.blocks.first().map(|b| b.data.as_slice()).context(tr!("存档里没有状态块", "the save has no state block"))
}

/// 第 `i` 个状态块导出的文件名。
fn block_name(i: usize) -> String {
    if i == 0 { "state.bin".to_owned() } else { format!("state{}.bin", i + 1) }
}

pub(crate) const THUMB_NAME: &str = "thumb.png";

/// 游戏目录和它的一层子目录里的 `.sav`。目录读不了报错。
fn saves(game: &Game) -> Result<Vec<PathBuf>> {
    let list = |d: &Path| -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(d).with_context(|| trf!("无法读取目录 {}", "cannot read the folder {}", d.display()))? {
            out.push(e.with_context(|| d.display().to_string())?.path());
        }
        Ok(out)
    };
    let mut out = Vec::new();
    for p in list(&game.root)? {
        if p.is_dir() {
            if p != game.work && !file_name(&p).starts_with('.') {
                out.extend(list(&p)?.into_iter().filter(|f| f.is_file() && ext_of(&file_name(f)) == "sav"));
            }
        } else if ext_of(&file_name(&p)) == "sav" {
            out.push(p);
        }
    }
    out.sort();
    let mut seen: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    for p in &out {
        let key = file_name(p).to_lowercase();
        if let Some(first) = seen.insert(key, p.clone()) {
            bail!(
                "{}",
                trf!(
                    "游戏里有两个同名存档 {} 和 {} — 导出到 save\\txt 时会互相覆盖",
                    "two saves have the same name: {} and {} — they would overwrite each other in save\\txt",
                    log::path(&first, &[game.root.as_path()]),
                    log::path(p, &[game.root.as_path()])
                )
            );
        }
    }
    Ok(out)
}

/// 状态块对应的变量文本的文件名。
fn vars_name(i: usize) -> String {
    block_name(i).replace(".bin", ".toml")
}

pub(crate) fn area(save: &Save) -> Area {
    if save.kind() == Kind::Global { Area::Global } else { Area::Slot }
}

/// 读文件：不存在是 None，别的错误报错。
fn read_opt(p: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| p.display().to_string()),
    }
}

/// 导出。块、缩略图能写的都写；变量表的排法、缩略图位置没核实过的，写完别的再报错。
/// 返回存档表的一行：种类、状态块大小、缩略图、备注。
fn export(save: &Save, spec: Option<Thumb>, cp: Codepage, dir: &Path) -> Result<[String; 4]> {
    let mut problems = Vec::new();
    for (i, b) in save.blocks.iter().enumerate() {
        fsx::write(&dir.join(block_name(i)), &b.data)?;
        match Layout::find(&b.data, area(save)) {
            Some(layout) => fsx::write(&dir.join(vars_name(i)), savevars::export(&b.data, &layout, &block_name(i), cp).as_bytes())?,
            None => problems.push(tr!(
                format!("{} 有 0x{:X} 字节，这一版 exe 的状态块结构没有核实过，变量没导出", block_name(i), b.data.len()),
                format!(
                    "{} has 0x{:X} {}: the state block layout of this exe build is not verified, no variables exported",
                    block_name(i),
                    b.data.len(),
                    log::noun(b.data.len(), "bytes")
                )
            )),
        }
    }
    let kind = match save.kind() {
        Kind::Global => tr!("全局存档", "global save"),
        Kind::Slot => tr!("存档槽", "save slot"),
    };
    let sizes = save.blocks.iter().map(|b| count(b.data.len())).collect::<Vec<_>>().join(" + ");
    let mut thumb = String::new();
    match locate(save, spec) {
        Ok(Some(t)) => {
            fsx::write(&dir.join(THUMB_NAME), &png::encode(&t.rgba(first(save)?)?, t.width, t.height)?)?;
            thumb = trf!("{}×{}，在 0x{:X}", "{}×{} at 0x{:X}", t.width, t.height, t.offset);
        }
        Ok(None) => {}
        Err(e) => problems.push(format!("{e:#}")),
    }
    let note = if save.tail.is_empty() {
        String::new()
    } else {
        tr!(
            format!("末尾有 {}旧文件的残留，原样保留", crate::cmd::counted(save.tail.len(), "字节", "bytes")),
            format!("{} of stale trailing data, kept as is", crate::cmd::counted(save.tail.len(), "字节", "bytes"))
        )
    };
    ensure!(problems.is_empty(), "{}", problems.join(tr!("；", "; ")));
    let single_byte = save.blocks.len() == 1 && save.blocks[0].data.len() == 1;
    let size_text = tr!(format!("{sizes} 字节"), format!("{sizes} {}", if single_byte { "byte" } else { "bytes" }));
    Ok([kind.to_owned(), size_text, thumb, note])
}

/// 检查存档工作目录里是否有不认识的多余文件或子目录。
fn check_save_dir_strays(dir: &Path, save: &Save, bases: &[&Path], task: &Task) -> Result<()> {
    let mut allowed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for i in 0..save.blocks.len() {
        allowed.insert(block_name(i).to_lowercase());
        allowed.insert(vars_name(i).to_lowercase());
    }
    if save.kind() == Kind::Slot {
        allowed.insert(THUMB_NAME.to_lowercase());
    }
    for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let p = e.with_context(|| dir.display().to_string())?.path();
        let lower = file_name(&p).to_lowercase();
        if p.is_dir() || !allowed.contains(&lower) {
            let err = anyhow::anyhow!("{}", tr!("不匹配存档导出的文件 — 改好名字或删掉", "matches no exported save file — fix its name or remove it"));
            task.item_failed(log::path(&p, bases), &err)?;
        }
    }
    Ok(())
}

/// 把 `dir` 里改过的东西放进 `save`；返回改了哪些。块的大小变了、缩略图大小不对报错。
fn import(save: &mut Save, spec: Option<Thumb>, write_cp: Option<Codepage>, dir: &Path) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    let thumb = match read_opt(&dir.join(THUMB_NAME))? {
        Some(file) => {
            let t = locate(save, spec)?.context(tr!("全局存档没有缩略图，thumb.png 用不上", "a global save has no thumbnail; thumb.png is not used"))?;
            Some((t, file))
        }
        None => None,
    };
    // 缩略图先按原存档取出来：PNG 和它不一样才算改过（免得没动过的 PNG 盖掉 state.bin 里直接改的图）。
    let old_thumb = match &thumb {
        Some((t, _)) => Some(t.rgba(first(save)?)?),
        None => None,
    };
    let area = area(save);
    for (i, b) in save.blocks.iter_mut().enumerate() {
        let name = block_name(i);
        // 变量文本和原块导出的一样且写回编码没变就是没改过；改过的放到（可能也改过的）二进制上面。
        let vars = match read_opt(&dir.join(vars_name(i)))? {
            Some(bytes) => {
                let text = String::from_utf8(bytes).with_context(|| trf!("{} 不是 UTF-8", "{} is not UTF-8", vars_name(i)))?;
                let layout = Layout::find(&b.data, area)
                    .with_context(|| trf!("{name} 的结构没有核实过，{} 用不上", "{name} has no verified layout; {} cannot be used", vars_name(i)))?;
                let doc: toml::Table = text.parse().with_context(|| vars_name(i))?;
                let cp = Codepage::parse(savevars::encoding_of(&doc).with_context(|| vars_name(i))?)?;
                let recoding = write_cp.is_some_and(|w| w != cp);
                (recoding || savevars::export(&b.data, &layout, &name, cp) != text).then_some(text)
            }
            None => None,
        };
        if let Some(data) = read_opt(&dir.join(&name))?
            && data != b.data
        {
            ensure!(
                data.len() == b.data.len(),
                "{}",
                tr!(
                    format!("{name} 的大小变了（{} → {} 字节）：引擎按 exe 里写死的大小读这块状态，不能写回", b.data.len(), data.len()),
                    format!(
                        "{name} changed size ({} → {} {}): the engine reads this block at the size fixed in the exe; refusing to write",
                        b.data.len(),
                        data.len(),
                        log::noun(data.len(), "bytes")
                    )
                )
            );
            b.data = data;
            changed.push(name.clone());
        }
        if let Some(text) = vars {
            let layout = Layout::find(&b.data, area).with_context(|| trf!("{name} 里找不到变量表", "no variable tables in {name}"))?;
            if savevars::import_with(&mut b.data, &layout, &text, write_cp).with_context(|| vars_name(i))? > 0 {
                changed.push(vars_name(i));
            }
        }
    }
    if let (Some((t, file)), Some(old)) = (thumb, old_thumb) {
        let (rgba, w, h) = png::decode(&file).with_context(|| THUMB_NAME.to_owned())?;
        if (w, h) != (t.width, t.height) {
            bail!("{}", trf!("{THUMB_NAME} 是 {w}×{h}，存档里的缩略图是 {}×{}", "{THUMB_NAME} is {w}×{h}, the save's thumbnail is {}×{}", t.width, t.height));
        }
        if rgba != old {
            let block = save.blocks.first_mut().context(tr!("存档里没有状态块", "the save has no state block"))?;
            t.put(&mut block.data, &rgba)?;
            changed.push(THUMB_NAME.to_owned());
        }
    }
    Ok(changed)
}

pub fn run(game: &Game, cmd: SavCmd, task: &Task) -> Result<()> {
    let bases = crate::cmd::bases(game);
    let all = saves(game)?;
    let (thumb_str, only, export_cp, import_cp) = match &cmd {
        SavCmd::Export(a) => {
            let cp = game.read_codepage(vnab_kit::cli::read_encoding(&a.encoding)?)?;
            (a.thumb.as_deref(), a.only.as_slice(), Some(cp), None)
        }
        SavCmd::Import(a) => {
            let cp = match a.encoding.as_deref() {
                Some(s) => vnab_kit::cli::read_encoding(s)?,
                None => None,
            };
            (a.thumb.as_deref(), a.only.as_slice(), None, cp)
        }
    };
    let exporting = export_cp.is_some();
    let spec = thumb_str.map(parse_spec).transpose()?;
    let wanted = |p: &PathBuf| only.is_empty() || only.iter().any(|o| file_name(p).eq_ignore_ascii_case(o));
    for o in only {
        ensure!(
            all.iter().any(|p| file_name(p).eq_ignore_ascii_case(o)),
            "{}",
            trf!("--only {o}：游戏里没有这个存档", "--only {o}: the game has no such save")
        );
    }
    let mut done = 0;
    // 导出：存档表（存档、种类、状态块、缩略图、备注）。
    let mut table = Table::new(&[tr!("存档", "Save"), tr!("状态块>", "State blocks>"), tr!("种类", "Kind"), tr!("缩略图", "Thumbnail"), tr!("备注", "Note")]);
    // 导入：先在内存中全部校验并 build()，0 失败后再统一落盘到 save\out。
    let mut pending: Vec<(PathBuf, Vec<u8>, Line)> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    if !exporting && only.is_empty() {
        let wk_root = game.at(Text::Save.wk());
        if wk_root.is_dir() {
            let known: std::collections::HashSet<String> = all.iter().map(|p| file_name(p).to_lowercase()).collect();
            for e in std::fs::read_dir(&wk_root).with_context(|| wk_root.display().to_string())? {
                let p = e.with_context(|| wk_root.display().to_string())?.path();
                if !p.is_dir() || !known.contains(&file_name(&p).to_lowercase()) {
                    let err = anyhow::anyhow!("{}", tr!("游戏里没有对应的存档 — 改好名字或删掉", "matches no save in the game — fix its name or remove it"));
                    task.item_failed(log::path(&p, &bases), &err)?;
                }
            }
        }
    }
    for path in all.into_iter().filter(|p| wanted(p)) {
        task.check()?;
        let name = file_name(&path);
        let dir = if exporting {
            game.at(Text::Save.txt()).join(&name)
        } else {
            // 写了 --only 的：txt、wk 都没有就报错；没写的：只压回导出过的。
            match super::wk_of(game, Text::Save, &name, only.is_empty(), task)? {
                Some(d) => d,
                None => continue,
            }
        };
        if exporting {
            let cp = export_cp.unwrap_or(crate::game::ENGINE_CODEPAGE);
            let r = task.each(&name, || -> Result<()> {
                let s = Save::parse(&fsx::read(&path)?, &game.keys.index, kind_of(&name))?;
                let [kind, sizes, thumb, note] = export(&s, spec, cp, &dir)?;
                table.row([name.clone(), sizes, kind, thumb, note]);
                Ok(())
            })?;
            if r.is_some() {
                done += 1;
            }
        } else {
            let r = task.each(&name, || -> Result<Option<(PathBuf, Vec<u8>, Line)>> {
                let mut s = Save::parse(&fsx::read(&path)?, &game.keys.index, kind_of(&name))?;
                check_save_dir_strays(&dir, &s, &bases, task)?;
                let changed = import(&mut s, spec, import_cp, &dir)?;
                if changed.is_empty() {
                    return Ok(None);
                }
                let built = s.build(&game.keys.index)?;
                let out = game.at(SAVE_OUT).join(&name);
                let what = changed.join(" · ");
                let line = Line::ok(Cat::Import, name.clone()).to(&out, &bases).value(what);
                Ok(Some((out, built, line)))
            })?;
            match r {
                Some(Some(item)) => pending.push(item),
                Some(None) => skipped.push(name),
                None => {}
            }
        }
    }
    if exporting {
        let head =
            Line::ok(Cat::Export, crate::cmd::counted(done, "存档", "saves")).to(&game.at(Text::Save.txt()), &bases).value(log::secs(task.secs())).total();
        if done > 0 {
            task.put(Group::new(head).all().open().with(table));
        } else {
            task.put(head);
        }
    } else {
        super::stop_on_failures(task, Cat::Import)?;
        for name in skipped {
            task.put(Line::info(Cat::Skip, name).value(tr!("无改动", "No changes")));
        }
        for (out, built, line) in pending {
            vnab_kit::incremental::atomic_write(&out, |tmp| std::fs::write(tmp, &built).with_context(|| tmp.display().to_string()))?;
            task.put(line);
            done += 1;
        }
        task.total(Line::ok(Cat::Import, crate::cmd::counted(done, "存档", "saves")));
    }
    task.summary()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::{Block, HEADER};

    #[test]
    fn spec() {
        assert_eq!(parse_spec("0x1F0:16X9").unwrap(), Thumb { offset: 0x1F0, width: 16, height: 9 });
        assert_eq!(parse_spec("496:16×9").unwrap(), Thumb { offset: 496, width: 16, height: 9 });
        for bad in ["", "128", "128x96", "x96", "0x:1x1", "a:128x96", "1:128x0"] {
            assert!(parse_spec(bad).is_err(), "{bad}");
        }
    }

    /// 导出 → 不改 → 导入：没有改动；改状态块、改缩略图：各自写进去；没核实的大小、改了大小：报错。
    #[test]
    fn export_import() {
        let tmp = crate::samples::TempDir::new("sav");
        let dir = tmp.0.clone();
        let mut block = vec![0u8; 3000];
        let t = Thumb { offset: 800, width: 8, height: 5 };
        let rgba: Vec<u8> = (0..40u32).flat_map(|i| [(i + 1) as u8, (i * 2 + 1) as u8, (i * 3 + 1) as u8, 255]).collect();
        t.put(&mut block, &rgba).unwrap();
        let mut header = crate::save::TEXT.to_vec();
        header.resize(HEADER, 0);
        let original = Save { header, blocks: vec![Block::new(block), Block::new(vec![0u8; 3000])], seed: 7, tail: Vec::new() };
        // 没核实的块、没写 --thumb：其余照写，最后报错。
        assert!(export(&original, None, Codepage::Cp932, &dir).is_err());
        assert!(dir.join("state.bin").is_file() && !dir.join(THUMB_NAME).exists());
        assert!(export(&original, Some(t), Codepage::Cp932, &dir).is_err(), "变量表的排法没核实");
        assert!(dir.join(THUMB_NAME).is_file());

        let mut s = original.clone();
        assert!(import(&mut s, Some(t), None, &dir).unwrap().is_empty());
        assert_eq!(s, original);

        // 改第二块。
        let mut data = original.blocks[1].data.clone();
        data[5] = 9;
        std::fs::write(dir.join("state2.bin"), &data).unwrap();
        assert_eq!(import(&mut s, Some(t), None, &dir).unwrap(), ["state2.bin"]);
        assert_eq!((s.blocks[1].data[5], &s.blocks[0]), (9, &original.blocks[0]));

        // 改缩略图：只动图那一段。
        let mut new = rgba.clone();
        new[..3].copy_from_slice(&[200, 100, 50]);
        std::fs::write(dir.join(THUMB_NAME), png::encode(&new, 8, 5).unwrap()).unwrap();
        let mut s = original.clone();
        assert_eq!(import(&mut s, Some(t), None, &dir).unwrap(), ["state2.bin", THUMB_NAME]);
        assert_eq!(t.rgba(&s.blocks[0].data).unwrap(), new);
        // 缩略图位置不知道：thumb.png 用不上，报错。
        assert!(import(&mut original.clone(), None, None, &dir).is_err());
        // 大小不对的 PNG、大小变了的块：报错。
        std::fs::write(dir.join(THUMB_NAME), png::encode(&new[..16], 2, 2).unwrap()).unwrap();
        assert!(import(&mut original.clone(), Some(t), None, &dir).is_err());
        std::fs::remove_file(dir.join(THUMB_NAME)).unwrap();
        std::fs::write(dir.join("state2.bin"), [1u8; 10]).unwrap();
        assert!(import(&mut original.clone(), Some(t), None, &dir).is_err());
    }

    /// 存档导入：先在内存中全量校验并 build，1 个失败全不写；拒绝多余杂文件与跨目录同名 .sav 冲突。
    #[test]
    fn save_import_atomic_and_checks_strays_and_duplicates() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::browse::tests::make_game("sav-atomic");
        let dir = &t.0;
        let keys = crate::crypt::Keys::default();
        let mut header = crate::save::TEXT.to_vec();
        header.resize(HEADER, 0);
        let mk_save = |val: u8| {
            let mut block = vec![0u8; 3000];
            block[0] = val;
            Save { header: header.clone(), blocks: vec![Block::new(block)], seed: 5, tail: Vec::new() }.build(&keys.index).unwrap()
        };
        std::fs::create_dir_all(dir.join("Save")).unwrap();
        std::fs::write(dir.join("Save").join("GlobalSave.sav"), mk_save(1)).unwrap();
        let game = Game::open(Some(dir.clone()), Some(dir.join("workplace")), None).unwrap();
        // 建工作稿目录并放入改动后的 state.bin + 多余杂文件 → 导入失败且 save\out 不落盘。
        let wk_dir = game.at(Text::Save.wk()).join("GlobalSave.sav");
        let mut edited = vec![0u8; 3000];
        edited[0] = 2;
        fsx::write(&wk_dir.join("state.bin"), &edited).unwrap();
        fsx::write(&wk_dir.join("stray.txt"), b"x").unwrap();
        assert!(run(&game, SavCmd::Import(ImportArg { thumb: None, encoding: None, only: vec!["GlobalSave.sav".into()] }), &Task::silent()).is_err());
        assert!(!game.at(SAVE_OUT).join("GlobalSave.sav").exists(), "有失败时不写 save\\out");
        std::fs::remove_file(wk_dir.join("stray.txt")).unwrap();
        // 去掉杂文件后导入成功（不依赖脚本 auto_codepage）。
        run(&game, SavCmd::Import(ImportArg { thumb: None, encoding: None, only: vec!["GlobalSave.sav".into()] }), &Task::silent()).unwrap();
        assert!(game.at(SAVE_OUT).join("GlobalSave.sav").is_file());
        // 跨目录同名 .sav 报错。
        std::fs::write(dir.join("GlobalSave.sav"), mk_save(3)).unwrap();
        assert!(saves(&game).is_err());
    }
}
