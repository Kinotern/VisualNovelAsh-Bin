//! The game's st_base/EX_ST rules, read through the existing resource interface.
use super::*;
use crate::tjsdata::{self, Data};
type At = (usize, usize);
type Key = (char, usize, usize, usize, usize);
type Rows = BTreeMap<Vec<usize>, Data>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct State {
    /// Body, exactly one face, optional permitted cheek, then declared accessories.
    pub parts: Vec<At>,
}
impl State {
    pub(super) fn plan(&self, game: &Game) -> Result<Plan> {
        ensure!((2..=16).contains(&self.parts.len()), "invalid character layer count");
        let mut parts = Vec::new();
        let mut scope = None;
        let mut cheek_seen = false;
        let mut accessory_seen = false;
        for (layer, &(a, i)) in self.parts.iter().enumerate() {
            let name = &game.archive(a)?.entry(i)?.name;
            let (role, person, size, pose, _) = key(name).context("invalid character part identity")?;
            let identity = (person, size, pose);
            if layer == 0 {
                scope = Some(identity);
            }
            ensure!(scope == Some(identity), "character parts have different characters, sizes or poses");
            let valid_role = match layer {
                0 => role == 'b',
                1 => role == 'f',
                _ if role == 'c' && !cheek_seen && !accessory_seen => {
                    cheek_seen = true;
                    true
                }
                _ if role == 'p' => {
                    accessory_seen = true;
                    true
                }
                _ => false,
            };
            ensure!(valid_role, "invalid body/expression/cheek/accessory layer order");
            parts.push(compose::member_part(game, name, a, i)?);
        }
        let (width, height) = parts[0].size;
        ensure!(width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 64 * 1024 * 1024, "invalid character canvas");
        // EX_ST places each image layer at the same X/Y; st_base uses pimage dx=dy=0.
        // Stage placement is shared by every part and does not change local offsets.
        parts[0].blend = compose::COPY;
        Ok(Plan { width, height, parts })
    }
}
fn key(name: &str) -> Option<Key> {
    if !is_image(name) {
        return None;
    }
    let name = leaf(name).to_ascii_lowercase();
    let (role, rest) = [('b', "stb"), ('c', "stc"), ('p', "stp"), ('f', "st")].into_iter().find_map(|(r, p)| name.strip_prefix(p).map(|s| (r, s)))?;
    let (person, rest) = rest.split_once("_s")?;
    let fields: Vec<_> = rest.split('_').collect();
    if fields.len() != 3 {
        return None;
    }
    let (person, size, pose, number) = (person.parse().ok()?, fields[0].parse().ok()?, fields[1].parse().ok()?, fields[2].parse().ok()?);
    (person > 0 && person <= 64 && size < 5 && pose > 0 && pose <= 16 && number <= 4096).then_some((role, person, size, pose, number))
}
fn indices(mut text: &str) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    while let Some(tail) = text.trim_start().strip_prefix('[') {
        let (number, tail) = tail.split_once(']')?;
        if number.trim().is_empty() || !number.trim().bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: usize = number.trim().parse().ok()?;
        if n > 4096 || out.len() >= 4 {
            return None;
        }
        out.push(n);
        text = tail;
    }
    (!out.is_empty() && text.trim().is_empty()).then_some(out)
}
/// Remove TJS comments without treating comment delimiters inside strings as syntax.
fn uncomment(source: &str) -> Result<String> {
    let chars: Vec<_> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let (mut i, mut quote) = (0, None);
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            i += 1;
            if c == '\\' && i < chars.len() {
                out.push(chars[i]);
                i += 1;
            } else if c == q {
                quote = None;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            out.push(' ');
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            out.push(' ');
            i += 2;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    i += 2;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            ensure!(closed, "unterminated character configuration comment");
        } else {
            if c == '\'' || c == '"' {
                quote = Some(c);
            }
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}
fn cheek_options(available: impl Iterator<Item = usize>, enabled: bool) -> Vec<usize> {
    let mut choices = vec![0];
    choices.extend(available);
    if enabled && choices.len() > 1 {
        choices.swap(0, 1);
    }
    choices
}
fn rows(source: &str, variable: &str) -> Result<Rows> {
    let mut rows = Rows::new();
    let source = uncomment(source)?;
    for line in source.lines() {
        let line = line.trim();
        let Some(tail) = line.strip_prefix(variable) else { continue };
        let Some((left, right)) = tail.split_once('=') else { continue };
        let Some(key) = indices(left) else { continue };
        let value = tjsdata::parse(right.trim().trim_end_matches(';')).with_context(|| format!("{variable}{left}"))?;
        rows.insert(key, value);
    }
    Ok(rows)
}
fn integer(v: &Data) -> Result<usize> {
    v.as_int().and_then(|n| usize::try_from(n).ok()).filter(|&n| n <= 4096).context("invalid character configuration number")
}
fn number(rows: &Rows, key: &[usize]) -> Result<usize> {
    rows.get(key).map(integer).transpose().map(|n| n.unwrap_or(0))
}
fn read(game: &Game, path: &str) -> Result<Option<String>> {
    let Some(at) = game.find(path) else { return Ok(None) };
    ensure!(game.archive(at.0)?.entry(at.1)?.size <= 1024 * 1024, "character configuration too large");
    read_text(game, at).map(Some)
}
pub(super) fn groups(game: &Game, task: &Task) -> Result<(Vec<Group>, Used)> {
    let Some(init) = read(game, "scenario/avan/Init_VariableSTAND.ks")? else { return Ok((Vec::new(), Used::new())) };
    let Some(mac) = read(game, "scenario/macro/Macro_Stand.ks")? else { return Ok((Vec::new(), Used::new())) };
    let Some(gallery) = read(game, "scenario/Extra/EX_Func.tjs")? else { return Ok((Vec::new(), Used::new())) };
    let Some(functions) = read(game, "scenario/GeneralFunc.tjs")? else { return Ok((Vec::new(), Used::new())) };
    // Match the actual loader declaration, rather than applying filename guesses to all games.
    if !["mp.STInfo.BaseStorage", "'stb'", "mp.STInfo.FaceStorage", "STI_DrFaceLink", "dx=0 dy=0"].iter().all(|s| mac.contains(s))
        || !gallery.contains("STIEX_DrPass")
        || !gallery.contains("STIEX_FcPass")
        || !functions.contains("GF_GetDecoInfo")
    {
        return Ok((Vec::new(), Used::new()));
    }
    let base = rows(&init, "STI_Base")?;
    let links = rows(&init, "STI_DrFaceLink")?;
    let no_cheek = rows(&init, "STI_NoCheekNum")?;
    let dr_pass = rows(&init, "STIEX_DrPass")?;
    let fc_pass = rows(&init, "STIEX_FcPass")?;
    let cheek_defaults = rows(&init, "STIEX_Cheek")?;
    let mut images = BTreeMap::<Key, At>::new();
    let mut raw_members = Used::new();
    for (name, at) in game.members() {
        if let Some(k) = key(name) {
            raw_members.insert(at);
            // Resolve extension and effective storage through the same loader as ordinary previews.
            images.insert(k, compose::find_image(game, leaf(name))?.unwrap_or(at));
        }
    }
    let mut groups = BTreeMap::<(usize, usize, usize), Vec<Item>>::new();
    let mut missing = BTreeSet::new();
    task.stage(tr!("组合身体与表情", "Combining bodies and expressions"), base.len() as u64);
    for (id, value) in &base {
        task.check()?;
        task.advance(1);
        if id.len() != 3 {
            continue;
        }
        let (person, pose, dress) = (id[0], id[1], id[2]);
        if number(&dr_pass, id)? != 0 {
            continue;
        }
        let Data::Array(values) = value else { anyhow::bail!("STI_Base must contain an array") };
        ensure!(!values.is_empty() && values.len() <= 16, "invalid character costume");
        let body_number = integer(&values[0])?;
        let accessories: Vec<_> = values.iter().skip(1).map(integer).collect::<Result<Vec<_>>>()?.into_iter().filter(|&n| n != 0).collect();
        let offset = number(&links, id)?;
        for size in 0..5 {
            let Some(&body) = images.get(&('b', person, size, pose, body_number)) else {
                if images.keys().any(|&(_, p, s, d, _)| (p, s, d) == (person, size, pose)) {
                    missing.insert(format!("stb{person}_s{size}_{pose}_{body_number}"));
                }
                continue;
            };
            let mut pictures = Vec::new();
            // The game's gallery lists logical faces from size 0, in [0,50).
            for face in 0..50 {
                if !images.contains_key(&('f', person, 0, pose, face)) || number(&fc_pass, &[person, pose, face])? != 0 {
                    continue;
                }
                let Some(&face_at) = images.get(&('f', person, size, pose, face + offset)) else {
                    missing.insert(format!("st{person}_s{size}_{pose}_{}", face + offset));
                    continue;
                };
                let enabled = cheek_defaults.get(&[person][..]).map(integer).transpose()?.unwrap_or(1) != 0;
                let cheeks = cheek_options((1..50).filter(|&n| images.contains_key(&('c', person, 0, pose, n))), enabled);
                let mut effective = BTreeSet::new();
                for choice in cheeks {
                    let cheek = if choice == 0 {
                        0
                    } else if let Some(v) = no_cheek.get(&[person, pose, face][..]) {
                        integer(v)?
                    } else {
                        choice
                    };
                    if !effective.insert(cheek) {
                        continue;
                    }
                    let mut parts = vec![body, face_at];
                    let mut valid = true;
                    for (role, n) in std::iter::once(('c', cheek)).chain(accessories.iter().map(|&n| ('p', n))) {
                        if n == 0 {
                            continue;
                        }
                        if let Some(&at) = images.get(&(role, person, size, pose, n)) {
                            parts.push(at);
                        } else {
                            missing.insert(format!("st{role}{person}_s{size}_{pose}_{n}"));
                            valid = false;
                        }
                    }
                    if valid {
                        pictures.push(Picture {
                            name: format!("{} {face} · {} {cheek}", tr!("表情", "Expression"), tr!("腮红", "Cheek")),
                            shape: Shape::CharacterComposite(State { parts }),
                        });
                    }
                }
            }
            if !pictures.is_empty() {
                groups.entry((person, pose, size)).or_default().push(Item { title: format!("{} {dress}", tr!("服装", "Costume")), pictures });
            }
        }
    }
    if !missing.is_empty() {
        task.warn_list(
            vnab_core::log::Cat::Preview,
            tr!("立绘组合缺少关联部件", "Character combinations have missing parts"),
            &missing.into_iter().collect::<Vec<_>>(),
        );
    }
    let groups: Vec<_> = groups
        .into_iter()
        .map(|((person, pose, size), mut items)| {
            // EX_ST_PauseSelect starts with costume selection index 1.
            if items.len() > 1 {
                let preferred = items.remove(1);
                items.insert(0, preferred);
            }
            Group {
                kind: tr!("立绘", "Sprites").into(),
                title: format!("{} {person} · {} {pose} · {} {size}", tr!("角色", "Character"), tr!("姿势", "Pose"), tr!("尺寸", "Size")),
                items,
                shelf: Shelf::Sprite,
            }
        })
        .collect();
    let raw = if groups.is_empty() { Used::new() } else { raw_members };
    Ok((groups, raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filenames_keep_character_size_pose_and_role_scoped() {
        assert_eq!(key("0/stb1_s0_2_3.tlg"), Some(('b', 1, 0, 2, 3)));
        assert_eq!(key("patch/st10_s4_1_12.TLG"), Some(('f', 10, 4, 1, 12)));
        assert_eq!(key("stp2_s2_1_1.tlg"), Some(('p', 2, 2, 1, 1)));
        assert!(key("st1_s0_1_2_more.tlg").is_none());
        assert!(key("st1_s8_1_2.tlg").is_none());
        assert!(key("st1_s0_1_2.txt").is_none());
    }
    #[test]
    fn explicit_tables_preserve_costume_links_and_comment_boundaries() {
        let source =
            "// STI_Base[1][1][0]=[9];\nSTI_Base[1][1][0] = [2,1,0]; // default\nSTI_Base[i][k] = [];\nSTI_Base[1][1][0]=[3,2];\nSTIEX_DrPass[1][1][4]=true;";
        let parsed = rows(source, "STI_Base").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[&vec![1, 1, 0]], Data::Array(vec![Data::Int(3), Data::Int(2)]));
        assert_eq!(number(&rows(source, "STIEX_DrPass").unwrap(), &[1, 1, 4]).unwrap(), 1);
        assert_eq!(number(&Rows::new(), &[1, 2, 3]).unwrap(), 0);
        assert!(rows("STI_Base[1][1][1]=call();", "STI_Base").is_err());
    }

    #[test]
    fn comments_and_default_cheek_follow_configuration() {
        let source = "/* old table\nSTI_Base[1][1][0]=[99];\n*/\nSTI_Base[1][1][0]=[2,1]; /* ignored */\n";
        let table = rows(source, "STI_Base").unwrap();
        assert_eq!(table[&vec![1, 1, 0]], Data::Array(vec![Data::Int(2), Data::Int(1)]));
        assert_eq!(uncomment(r#"var x="https://example/*literal*/"; // gone"#).unwrap().trim(), r#"var x="https://example/*literal*/";"#);
        assert!(uncomment("/* unfinished").is_err());
        assert_eq!(cheek_options([1, 2].into_iter(), true), vec![1, 0, 2]);
        assert_eq!(cheek_options([1, 2].into_iter(), false), vec![0, 1, 2]);
        assert_eq!(cheek_options(std::iter::empty(), true), vec![0]);
    }
    #[test]
    fn declared_bodies_faces_cheeks_and_accessories_render_exclusively() {
        let temp = crate::samples::TempDir::new("ousama-body-face");
        let png = |pixels: Vec<u8>| crate::images::to_png(&Image { width: 2, height: 2, rgba: pixels }).unwrap();
        let body = png([0, 0, 200, 255].repeat(4));
        let face1 = png(vec![255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let face2 = png(vec![255, 255, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let cheek = png(vec![0, 0, 0, 0, 0, 255, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
        let accessory = png(vec![0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0]);
        let init=b"STIEX_Cheek[1]=false;\nSTI_Base[1][1][0]=[1,1,0];\nSTI_Base[1][1][1]=[2,0,0];\nSTI_Base[1][1][3]=[1,0,0];\nSTIEX_DrPass[1][1][3]=true;\nSTIEX_FcPass[1][1][3]=true;\nSTI_NoCheekNum[1][1][2]=0;\nSTI_Base[1][1][4]=[99,0];\nSTI_Base[1][1][5]=[1,0];\nSTI_DrFaceLink[1][1][5]=49;";
        let mac = b"mp.STInfo.BaseStorage 'stb' mp.STInfo.FaceStorage STI_DrFaceLink dx=0 dy=0";
        let files: Vec<(&str, &[u8], bool)> = vec![
            ("scenario/avan/Init_VariableSTAND.ks", init, false),
            ("scenario/macro/Macro_Stand.ks", mac, false),
            ("scenario/Extra/EX_Func.tjs", b"STIEX_DrPass STIEX_FcPass", false),
            ("scenario/GeneralFunc.tjs", b"GF_GetDecoInfo", false),
            ("0/stb1_s0_1_1.png", &body, false),
            ("0/stb1_s0_1_2.png", &body, false),
            ("0/st1_s0_1_1.png", &face1, false),
            ("0/st1_s0_1_2.png", &face2, false),
            ("0/st1_s0_1_3.png", &face1, false),
            ("0/stc1_s0_1_1.png", &cheek, false),
            ("0/stp1_s0_1_1.png", &accessory, false),
            ("0/st1_s0_2_1.png", &face1, false),
        ];
        crate::xp3::tests::create(&files, &crate::keys::Scheme::Plain, &temp.0.join("data.xp3"));
        let game = Game::open(Some(temp.0.clone()), None).unwrap();
        #[derive(Clone)]
        struct Records(Arc<Mutex<Vec<String>>>);
        impl vnab_core::task::Sink for Records {
            fn record(&self, record: &vnab_core::log::Record) {
                self.0.lock().unwrap().push(format!("{record:?}"));
            }
        }
        let messages = Arc::new(Mutex::new(Vec::new()));
        let (groups, raw) = groups(&game, &Task::new(Records(messages.clone()))).unwrap();
        let messages = messages.lock().unwrap().join("\n");
        assert!(messages.contains("stb1_s0_1_99"));
        assert!(messages.contains("st1_s0_1_50"));
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].items.len(), 2);
        assert_eq!(raw.len(), 8);
        assert!(groups[0].items[0].title.ends_with(" 1"));
        let original = groups[0].items.iter().position(|i| i.title.ends_with(" 0")).unwrap();
        let item = &groups[0].items[original];
        assert_eq!(item.pictures.len(), 3);
        let restored = ViewerCache::from_bytes(&ViewerCache::from_groups(&groups).to_bytes().unwrap()).unwrap().into_groups().unwrap();
        assert_eq!(restored[0].shelf, Shelf::Sprite);
        let Shape::CharacterComposite(before) = &groups[0].items[original].pictures[0].shape else { panic!() };
        let Shape::CharacterComposite(after) = &restored[0].items[original].pictures[0].shape else { panic!() };
        assert_eq!(before.parts, after.parts);
        let body = game.find("0/stb1_s0_1_1.png").unwrap();
        let face = game.find("0/st1_s0_1_1.png").unwrap();
        let cheek = game.find("0/stc1_s0_1_1.png").unwrap();
        let other_pose = game.find("0/st1_s0_2_1.png").unwrap();
        for parts in [vec![body, body], vec![face, body], vec![body, other_pose], vec![body, face, face], vec![body, face, cheek, cheek]] {
            assert!(State { parts }.plan(&game).is_err());
        }
        let cache = Cache::default();
        let mut pixels = Vec::new();
        for picture in &item.pictures {
            let Shape::CharacterComposite(state) = &picture.shape else { panic!() };
            let plan = state.plan(&game).unwrap();
            assert_eq!((plan.width, plan.height), (2, 2));
            assert!(plan.parts.iter().all(|p| (p.left, p.top) == (0, 0)));
            assert_eq!(plan.parts.iter().filter(|p| key(&p.name).unwrap().0 == 'f').count(), 1);
            let image = compose::render(&game, &cache, &plan).unwrap();
            assert_eq!(&image.rgba[8..12], &[255, 255, 255, 255]); // selected costume accessory
            assert_eq!(&image.rgba[12..16], &[0, 0, 200, 255]); // transparent overlay preserves body
            pixels.push(image.rgba);
        }
        assert_eq!(&pixels[0][..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[0][4..8], &[0, 0, 200, 255]);
        assert_eq!(&pixels[1][4..8], &[0, 255, 0, 255]);
        assert_eq!(&pixels[2][..4], &[255, 255, 0, 255]);
        assert_eq!(&pixels[2][4..8], &[0, 0, 200, 255]); // forbidden cheek was not added
    }

    #[test]
    #[ignore = "requires VNAB_OUSAMA_GAME; uses normal existing resource APIs"]
    fn installed_character_compositions() -> Result<()> {
        let root = std::env::var_os("VNAB_OUSAMA_GAME").context("VNAB_OUSAMA_GAME")?;
        let game = Arc::new(Game::open(Some(root.into()), None)?);
        let task = Task::silent();
        let (groups, raw) = groups(&game, &task)?;
        ensure!(!groups.is_empty(), "no declared character groups");
        println!(
            "CHARACTERS groups={} costume_items={} combinations={} raw={}",
            groups.len(),
            groups.iter().map(|g| g.items.len()).sum::<usize>(),
            groups.iter().flat_map(|g| &g.items).map(|i| i.pictures.len()).sum::<usize>(),
            raw.len()
        );
        let mut people = BTreeSet::new();
        let mut renders = 0;
        let mut changes = 0;
        let cache = Cache::default();
        for group in &groups {
            let item = &group.items[0];
            let Shape::CharacterComposite(state) = &item.pictures[0].shape else { anyhow::bail!("wrong shape") };
            let name = &game.archive(state.parts[0].0)?.entry(state.parts[0].1)?.name;
            let (_, person, size, pose, _) = key(name).context("body identity")?;
            // Full-resolution metadata for all, representative real rendering for each person and pose.
            if size != 2 {
                continue;
            }
            people.insert(person);
            let mut previous = None;
            let mut seen_faces = BTreeSet::new();
            for picture in item
                .pictures
                .iter()
                .filter(|p| match &p.shape {
                    Shape::CharacterComposite(state) => seen_faces.insert(state.parts[1]),
                    _ => false,
                })
                .take(2)
            {
                let Shape::CharacterComposite(state) = &picture.shape else { anyhow::bail!("wrong shape") };
                let plan = state.plan(&game)?;
                let image = compose::render(&game, &cache, &plan)?;
                ensure!(image.rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0), "empty composition");
                if let Some(bytes) = &previous
                    && bytes != &image.rgba
                {
                    changes += 1;
                }
                if let Some(out) = std::env::var_os("VNAB_OUSAMA_PREVIEWS") {
                    let dir = std::path::PathBuf::from(out);
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(dir.join(format!("character-{person}-pose-{pose}-{}.png", renders)), crate::images::to_png(&image)?)?;
                }
                previous = Some(image.rgba);
                renders += 1;
            }
        }
        ensure!(people.len() >= 10, "missing characters: {people:?}");
        ensure!(changes >= 10, "insufficient visible expression changes: {changes}");
        println!("RENDERED people={} images={renders} expression_changes={changes}", people.len());
        // Also exercise the public gallery selection / cache / layer info path.
        let viewer = Viewer::new(&game)?;
        let index = viewer.index();
        let group = index.iter().find(|g| g.shelf == Shelf::Sprite).context("sprite shelf")?;
        let item = &group.items[0];
        let variants = viewer.variants(&item.key);
        ensure!(!variants.is_empty(), "no selectable expressions");
        let info = viewer.info(&item.key, &variants[0].0).context("gallery info")?;
        ensure!(info.layers.len() >= 2, "uncomposed gallery output");
        println!("GALLERY variant_count={} layers={} canvas={:?}", variants.len(), info.layers.len(), info.canvas);
        let export = crate::samples::TempDir::new("ousama-public-export");
        ensure!(viewer.export(&[(item.key.clone(), variants[0].0.clone())], &export.0, &task)? == 1, "export failed");
        let files = vnab_core::workplace::files_under(&export.0)?;
        let png = files.iter().find(|p| p.extension().is_some_and(|e| e == "png")).context("exported PNG")?;
        let decoded = images::decode(&std::fs::read(export.0.join(png))?)?;
        let frame = viewer.render(&item.key, &variants[0].0, &task)?.remove(0);
        ensure!((decoded.width, decoded.height) == (frame.width, frame.height) && decoded.rgba == frame.pixels, "export/preview mismatch");
        println!("EXPORT matches preview pixels and original dimensions");
        Ok(())
    }
}
