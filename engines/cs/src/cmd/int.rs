//! `vnab cs int`：KIF 封包（.int）的列表、解包、回封、新建，以及文件名密钥。

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use rayon::prelude::*;
use vnab_core::log::{Cat, Group, Line, Pairs, Table, count, hash, size};

use vnab_core::workplace::ARCHIVE_UNPACK;

use super::ui;
use crate::game::{Change, Game, Target, ext_of, file_name, member_name, member_path, walk};

#[derive(Subcommand)]
pub enum IntCmd {
    /// 列出封包成员：名字、大小、偏移
    List {
        /// 封包名（如 scene.int）或 .int 文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 解包：成员原样解密写出，到 <工作目录>\archive\unpack\<封包名>\
    Extract {
        /// 封包名或 .int 文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 回封：用 <工作目录>\archive\unpack 里改过的文件替换成员，写到 <工作目录>\archive\out\<封包名>（没改的成员原样保留）
    Pack {
        /// 封包名，可多个；默认解包目录里有的全部
        arcs: Vec<String>,
    },
    /// 新建封包：把一个目录里的全部文件打成 .int
    Build {
        /// 源目录
        dir: PathBuf,
        /// 输出的 .int 文件
        out: PathBuf,
        /// 不加密（默认按游戏的文件名密钥加密，和原版一样）
        #[arg(long)]
        plain: bool,
    },
    /// 文件名密钥：显示从 exe 取得（或反推出）的密钥；--find 不看 exe，只凭封包内容反推
    Key {
        /// 只凭封包内容签名反推（核对全部封包，唯一才认）
        #[arg(long)]
        find: bool,
    },
}

pub fn run(game: &mut Game, cmd: IntCmd) -> Result<()> {
    match cmd {
        IntCmd::List { arcs } => list(game, &arcs),
        IntCmd::Extract { arcs } => extract(game, &arcs),
        IntCmd::Pack { arcs } => pack(game, &arcs),
        IntCmd::Build { dir, out, plain } => build(game, &dir, &out, plain),
        IntCmd::Key { find } => key(game, find),
    }
}

/// 参数里的封包名；为空时是游戏目录下全部。
fn arc_names(game: &Game, arcs: &[String]) -> Result<Vec<String>> {
    if !arcs.is_empty() {
        return Ok(arcs.to_vec());
    }
    Ok(game.archives()?.iter().map(|p| file_name(p)).collect())
}

/// 打开一个封包：整个游戏（没写封包名）时打不开的记成失败接着做，点名的打不开就报错。
fn open_named(game: &mut Game, name: &str, whole: bool) -> Result<Option<std::sync::Arc<crate::game::OpenInt>>> {
    if whole { game.open_or_fail(name) } else { game.open(name).map(Some) }
}

fn list(game: &mut Game, arcs: &[String]) -> Result<()> {
    let task = game.task.clone();
    // 引用表（[`crate::refs`]）：“引用”列写未引用；算不出来时说一声，不写这一列。
    let refs = match game.root.clone() {
        Some(root) => {
            game.patches()?;
            match crate::refs::Index::open(&root, &task) {
                Ok(i) => Some(i),
                Err(e) => {
                    task.put(Line::warn(Cat::Note, trf!("无法确定未引用的成员：{e:#}", "Cannot tell which members are unreferenced: {e:#}")));
                    None
                }
            }
        }
        None => None,
    };
    let mut listed_arcs = 0usize;
    let mut listed_members = 0usize;
    for name in arc_names(game, arcs)? {
        task.check()?;
        let Some(int) = open_named(game, &name, arcs.is_empty())? else { continue };
        let a = &int.archive;
        let total: u64 = a.entries.iter().map(|e| u64::from(e.size)).sum();
        // update 只对游戏自己的封包说（别处的 .int 不在引擎的查找次序里）。
        let in_game = game.root.as_deref().is_some_and(|r| int.path.parent() == Some(r));
        let refs = refs.as_ref().filter(|_| in_game);
        let mut raw_rows: Vec<(String, String, String, &'static str, String, &'static str)> = Vec::with_capacity(a.entries.len());
        let mut any_update = false;
        let mut unused = 0usize;
        for (i, e) in a.entries.iter().enumerate() {
            task.check()?;
            let update = if in_game { game.update_of(&int, i).unwrap_or_default() } else { String::new() };
            any_update |= !update.is_empty();
            let ref_col = match refs {
                Some(r) => match r.refs(&crate::refs::member_key(&int.path, i)) {
                    vnab_core::browse::Refs::Unused => {
                        unused += 1;
                        tr!("未引用", "unreferenced")
                    }
                    _ => "",
                },
                None => "",
            };
            raw_rows.push((
                e.name.clone(),
                format!("0x{:X}", e.offset),
                size(u64::from(e.size)),
                crate::game::member_compression_label(&e.name),
                update,
                ref_col,
            ));
        }
        let mut head = vec![tr!("成员", "Member"), tr!("偏移>", "Offset>"), tr!("大小>", "Size>"), tr!("压缩", "Compression")];
        if any_update {
            head.push("update");
        }
        if unused > 0 {
            head.push(tr!("引用", "Refs"));
        }
        let mut table = Table::new(&head);
        for (mname, off, sz, comp, update, ref_col) in raw_rows {
            let mut row = vec![mname, off, sz, comp.to_owned()];
            if any_update {
                row.push(update);
            }
            if unused > 0 {
                row.push(ref_col.to_owned());
            }
            table.row(row);
        }
        let enc_label = if a.encrypted() { "Blowfish-LE" } else { tr!("明文", "Plain") };
        let mut val_parts = vec![crate::many(a.entries.len(), "成员", "members"), size(total)];
        if unused > 0 {
            val_parts.push(trf!("{} 未引用", "{} unreferenced", count(unused)));
        }
        let head_line = Line::info(Cat::List, trf!("{}（{enc_label}）", "{} ({enc_label})", int.name())).value(val_parts.join(" · "));
        task.put(Group::new(head_line).all().open().with(table));
        listed_arcs += 1;
        listed_members += a.entries.len();
    }
    task.total(Line::ok(Cat::List, format!("{} · {}", crate::many(listed_arcs, "封包", "archives"), crate::many(listed_members, "成员", "members"))));
    task.summary()
}

fn extract(game: &mut Game, arcs: &[String]) -> Result<()> {
    let task = game.task.clone();
    let out = game.at(ARCHIVE_UNPACK);
    let [w, r] = game.bases();
    let bases = [w.as_path(), r.as_path()];
    let (mut total, mut arcs_done) = (0usize, 0usize);
    for name in arc_names(game, arcs)? {
        task.check()?;
        let Some(int) = open_named(game, &name, arcs.is_empty())? else { continue };
        let dir = out.join(file_name(std::path::Path::new(&name)));
        let n = int.archive.entries.len();
        task.stage(&name, n as u64);
        // 名字只差大小写的成员在磁盘上是同一个文件。
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (i, e) in int.archive.entries.iter().enumerate() {
            if let Some(j) = seen.insert(e.name.replace('/', "\\").to_lowercase(), i) {
                bail!("{}", trf!("{name} 的第 {j} 个和第 {i} 个成员同名（{}），不能一起解包", "members {j} and {i} of {name} have the same name ({})", e.name));
            }
        }
        let done: Vec<bool> = (0..n)
            .into_par_iter()
            .map(|i| -> Result<bool, vnab_core::Cancelled> {
                task.check()?;
                let name = &int.archive.entries[i].name;
                let r = (|| -> Result<()> {
                    let path = member_path(&dir, name).with_context(|| {
                        trf!("成员名 {name} 会写到解包目录外面，跳过不了，请检查封包", "Member name {name} would escape the output folder; check the archive")
                    })?;
                    crate::fsx::write(&path, &int.read(i)?)
                })();
                task.advance(1);
                match r {
                    Ok(()) => Ok(true),
                    Err(e) => task.item_failed(format!("{}/{name}", int.name()), &e).map(|()| false),
                }
            })
            .collect::<Result<_, _>>()?;
        let k = done.iter().filter(|&&d| d).count();
        task.end(Line::ok(Cat::Unpack, int.name()).to(&dir, &bases).value(crate::many(k, "成员", "members")));
        total += k;
        arcs_done += 1;
    }
    task.total(Line::ok(Cat::Unpack, format!("{} · {}", crate::many(arcs_done, "封包", "archives"), crate::many(total, "成员", "members"))));
    task.summary()
}

fn pack(game: &mut Game, arcs: &[String]) -> Result<()> {
    let task = game.task.clone();
    let from = game.at(ARCHIVE_UNPACK);
    let names: Vec<String> = if arcs.is_empty() {
        let mut v: Vec<String> = Vec::new();
        for e in std::fs::read_dir(&from).with_context(|| trf!("没有解包目录 {}", "No extracted directory {}", from.display()))? {
            let p = e?.path();
            let n = file_name(&p);
            ensure!(p.is_dir() && ext_of(&n) == "int", "{}", trf!("{} 不是解包出来的封包目录", "{} is not an extracted archive folder", p.display()));
            v.push(n);
        }
        v.sort();
        v
    } else {
        arcs.to_vec()
    };
    // 先全部比对好，有一处不对就什么都不写。
    let mut all: Vec<Vec<Change>> = Vec::new();
    for name in names {
        task.check()?;
        let int = game.open(&name)?;
        let dir = from.join(file_name(std::path::Path::new(&name)));
        ensure!(dir.is_dir(), "{}", trf!("没有解包目录 {}", "No extracted directory {}", dir.display()));
        // 只替换内容和游戏原版不同的成员（磁盘上没有的算没改）；读不出的、目录里多出来的都报错（新增成员用 pak build）。
        let changed: Vec<Change> = (0..int.archive.entries.len())
            .into_par_iter()
            .map(|i| -> Result<Option<Change>> {
                let name = &int.archive.entries[i].name;
                let p = member_path(&dir, name).with_context(|| {
                    trf!("成员名 {name} 在解包目录外面，请检查封包", "Member name {name} is outside the extracted folder; check the archive")
                })?;
                let Some(data) = crate::game::read_if_exists(&p)? else { return Ok(None) };
                Ok((data != int.read(i)?).then(|| (Target::Member { int: int.clone(), index: i }, data)))
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        let known: std::collections::HashSet<String> = int.archive.entries.iter().map(|e| crate::merged::normal(&e.name)).collect();
        let extra: Vec<String> = walk(&dir)?.iter().map(|p| member_name(&dir, p)).filter(|n| !known.contains(&crate::merged::normal(n))).collect();
        ensure!(
            extra.is_empty(),
            "{}",
            tr!(
                format!(
                    "{name}：{} 个文件不是原有成员，没有回封（新增成员请用 pak build）：{}",
                    extra.len(),
                    extra.iter().take(5).cloned().collect::<Vec<_>>().join("、")
                ),
                format!(
                    "{name}: {} {} {} not existing members, nothing was packed (use pak build to add members): {}",
                    extra.len(),
                    vnab_core::log::noun(extra.len(), "files"),
                    vnab_core::log::verb(extra.len(), "is", "are"),
                    extra.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                )
            )
        );
        if changed.is_empty() {
            task.put(Line::info(Cat::Skip, name).value(tr!("无改动", "No changes")));
            continue;
        }
        all.push(changed);
    }
    let edits: Vec<Change> = all.into_iter().flatten().collect();
    if edits.is_empty() {
        return Ok(());
    }
    ui::pack(game, edits)
}

fn build(game: &mut Game, dir: &std::path::Path, out: &std::path::Path, plain: bool) -> Result<()> {
    let task = game.task.clone();
    if !dir.is_dir() {
        bail!(trf!("{} 不是目录", "{} is not a directory", dir.display()));
    }
    let files = walk(dir)?;
    let members: Vec<(String, Vec<u8>)> = files.iter().map(|p| Ok((member_name(dir, p), crate::fsx::read(p)?))).collect::<Result<_>>()?;
    let key = if plain { None } else { game.key()? };
    if !plain && key.is_none() {
        bail!(tr!(
            "没有文件名密钥，无法按原版方式加密；用 --plain 生成不加密的封包，用 --game 指定游戏目录，或用 --name-key 指定密钥",
            "No name key, cannot encrypt like the original; use --plain for an unencrypted archive, or pass --game / --name-key"
        ));
    }
    // 新封包的 Blowfish 种子：取当前时间（原版每个封包的种子也各不相同，读取时从第 0 行取出）。
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).context(tr!("系统时钟早于 1970 年", "the system clock is before 1970"))?;
    let seed = now.subsec_nanos() ^ now.as_secs() as u32;
    let layout = if plain { crate::int::Layout::Plain } else { crate::int::Layout::Encrypted { seed } };
    let bytes = crate::int::Archive::build(&members, layout, key)?;
    crate::fsx::write(out, &bytes)?;
    let [w, r] = game.bases();
    let enc = if plain { tr!("明文", "Plain") } else { "Blowfish-LE" };
    task.put(Line::ok(Cat::Pack, trf!("新建封包（{enc}）", "New archive ({enc})")).to(out, &[&w, &r]).value(crate::many(members.len(), "成员", "members")));
    task.total(Line::ok(Cat::Pack, format!("{} · {}", crate::many(1, "封包", "archives"), crate::many(members.len(), "成员", "members"))));
    Ok(())
}

fn key(game: &mut Game, find: bool) -> Result<()> {
    let task = game.task.clone();
    let root = game.root()?.to_path_buf();
    let exe_keys = crate::int::game_keys(&root)?;
    let emit_exe_pairs = |exes: &[String], k: &crate::int::ExeKeys| {
        let mut kv = Pairs::new("");
        kv.add(tr!("主程序", "Executable"), exes.join(" · "));
        kv.add("KEY_CODE", k.key_code.as_ref().map_or_else(|| tr!("无", "None").to_owned(), |c| crate::io::hex(c)));
        let bf_hex = crate::io::hex(&k.blowfish);
        let bf_txt = String::from_utf8_lossy(&k.blowfish);
        kv.add("Blowfish-LE", trf!("{bf_hex}（\"{bf_txt}\"）", "{bf_hex} (\"{bf_txt}\")"));
        kv.add("V_CODE2", hash(&crate::io::hex(&k.v_code2)));
        kv.add(tr!("口令", "Passphrase"), format!("\"{}\"", crate::text::decode(&k.passphrase, crate::text::ENGINE)));
        kv.add(tr!("文件名密钥", "Name key"), format!("0x{:08X}", k.name_key.0));
        task.put(kv);
    };
    if !exe_keys.is_empty() {
        let first = &exe_keys[0].1;
        let same = exe_keys.iter().all(|(_, k)| k.name_key == first.name_key && k.blowfish == first.blowfish && k.passphrase == first.passphrase);
        if same {
            let names: Vec<String> = exe_keys.iter().map(|(p, _)| file_name(p)).collect();
            emit_exe_pairs(&names, first);
        } else {
            for (p, k) in &exe_keys {
                emit_exe_pairs(&[file_name(p)], k);
            }
        }
    }
    if find {
        let maps = crate::int::map_all(&game.archives()?)?;
        let slices: Vec<&[u8]> = maps.iter().map(|m| &m[..]).collect();
        let k = crate::int::find_key(&slices)?;
        task.total(Line::ok(Cat::Key, trf!("0x{:08X}（内容签名反推）", "0x{:08X} (recovered from signatures)", k.0)));
        return Ok(());
    }
    match crate::int::game_key_source(&root)? {
        Some((k, source)) => {
            let from = match source {
                crate::int::KeySource::Given => "--name-key",
                crate::int::KeySource::Exe(_) => "V_CODE2",
                crate::int::KeySource::Found => tr!("内容签名反推", "recovered from signatures"),
            };
            task.total(Line::ok(Cat::Key, trf!("0x{:08X}（{from}）", "0x{:08X} ({from})", k.0)));
        }
        None => task.total(Line::info(Cat::Key, tr!("无加密封包，无需文件名密钥", "No encrypted archive; no name key needed"))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::int::{Archive, Layout};
    use vnab_core::workplace::ARCHIVE_OUT;

    fn game(name: &str) -> (crate::samples::TempDir, Game) {
        let tmp = crate::samples::temp_dir(name);
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config").join("startup.xml"), "<INT><int00><name>image</name><int>a.int</int><ext>hg3</ext><dir>image</dir></int00></INT>")
            .unwrap();
        for n in ["a.int", "b.int"] {
            let m = vec![("x.txt".to_owned(), b"1".to_vec()), ("d\\y.txt".to_owned(), b"2".to_vec())];
            std::fs::write(root.join(n), Archive::build(&m, Layout::Plain, None).unwrap()).unwrap();
        }
        std::fs::write(root.join("a.exe"), b"not a pe").unwrap();
        let g = Game::new(Some(root), Some(tmp.0.join("work")), &vnab_core::Task::silent()).unwrap();
        (tmp, g)
    }

    /// 记下任务写出的记录。
    struct Keep(std::sync::Arc<std::sync::Mutex<Vec<vnab_core::log::Record>>>);

    impl vnab_core::task::Sink for Keep {
        fn record(&self, r: &vnab_core::log::Record) {
            self.0.lock().unwrap().push(r.clone());
        }
    }

    /// 控制台的写法：列表是一组一个封包（表里有 update 列），解包每个封包一行 + 合计，没改动的写“跳过”，回封写“回封”行 + 合计。
    #[test]
    fn console_records() {
        use vnab_core::log::Record;
        // 类别词随界面语言：别的测试改语言时等一等。
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (tmp, g) = game("records");
        let root = g.root.clone().unwrap();
        let m = vec![("x.txt".to_owned(), b"new".to_vec())];
        std::fs::write(root.join("update01.int"), Archive::build(&m, Layout::Plain, None).unwrap()).unwrap();
        let kept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let task = vnab_core::Task::new(Keep(kept.clone()));
        let mut g = Game::new(Some(root), Some(tmp.0.join("work")), &task).unwrap();
        let take = || std::mem::take(&mut *kept.lock().unwrap());
        list(&mut g, &["a.int".to_owned()]).unwrap();
        let got = take();
        let [Record::Group(grp), Record::Line(tot)] = got.as_slice() else { panic!("{got:#?}") };
        assert_eq!((grp.head.cat.as_str(), grp.shown, grp.open), (Cat::List.name(), 0, true));
        assert!(grp.head.text.starts_with("a.int"), "{}", grp.head.text);
        assert!(tot.total && tot.cat == Cat::List.name());
        let Some(Record::Table(t)) = grp.body.last() else { panic!("{grp:#?}") };
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0][4], "update01.int", "x.txt 有 update");
        assert_eq!(t.rows[1][4], "");

        extract(&mut g, &[]).unwrap();
        let got = take();
        let lines: Vec<&vnab_core::log::Line> = got.iter().filter_map(|r| if let Record::Line(l) = r { Some(l) } else { None }).collect();
        assert_eq!(lines.len(), 4, "三个封包各一行 + 合计：{got:#?}");
        assert!(lines[0].text.starts_with("a.int → archive/unpack/a.int") && lines[0].cat == Cat::Unpack.name());
        assert!(lines[3].total && lines[3].value.ends_with(" s"));

        pack(&mut g, &[]).unwrap();
        let got = take();
        assert!(got.iter().all(|r| matches!(r, Record::Line(l) if l.cat == Cat::Skip.name())), "{got:#?}");
        std::fs::write(ARCHIVE_UNPACK.under(&tmp.0.join("work")).join("b.int").join("x.txt"), b"9").unwrap();
        pack(&mut g, &[]).unwrap();
        let got = take();
        let packed: Vec<&vnab_core::log::Line> =
            got.iter().filter_map(|r| if let Record::Line(l) = r { Some(l) } else { None }).filter(|l| l.cat == Cat::Pack.name()).collect();
        assert_eq!(packed.len(), 2, "{got:#?}");
        assert!(packed[0].text.ends_with("→ archive/out/b.int") && packed[0].full.ends_with("b.int") && !packed[0].value.is_empty());
        assert!(packed[1].total);
    }

    /// 改了的进封包；多出来的文件、不是封包的目录报错；一个封包不对，别的也不写。
    #[test]
    fn pack_consumes_everything_or_fails() {
        let (tmp, mut g) = game("pack");
        extract(&mut g, &[]).unwrap();
        pack(&mut g, &[]).unwrap();
        let out = ARCHIVE_OUT.under(&tmp.0.join("work"));
        assert!(!out.exists(), "没改不回封");
        let un = ARCHIVE_UNPACK.under(&tmp.0.join("work"));
        std::fs::write(un.join("a.int").join("d").join("y.txt"), b"new").unwrap();
        std::fs::write(un.join("b.int").join("stray.txt"), b"?").unwrap();
        assert!(pack(&mut g, &[]).is_err());
        assert!(!out.exists(), "有一个不对就都不写");
        std::fs::remove_file(un.join("b.int").join("stray.txt")).unwrap();
        // 读不出来的（这里是同名目录）不算没改。
        std::fs::remove_file(un.join("b.int").join("x.txt")).unwrap();
        std::fs::create_dir(un.join("b.int").join("x.txt")).unwrap();
        assert!(pack(&mut g, &[]).is_err());
        std::fs::remove_dir(un.join("b.int").join("x.txt")).unwrap();
        pack(&mut g, &[]).unwrap();
        let a = crate::game::OpenInt::load(&out.join("a.int"), None).unwrap();
        assert_eq!(a.read(1).unwrap(), b"new");
        assert!(!out.join("b.int").exists(), "磁盘上没有的算没改");
        std::fs::write(un.join("note.txt"), b"?").unwrap();
        assert!(pack(&mut g, &[]).is_err());
        assert!(pack(&mut g, &["zz.int".to_owned()]).is_err());
    }
}
