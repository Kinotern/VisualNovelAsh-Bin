//! Script-declared PNG sprite parts and native fgpos offsets. Never executes Lua.
use crate::{
    catalog::Catalog,
    lua::{self, Value},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Read,
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::{Facet, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf},
};
#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    path: String,
    x: i32,
    y: i32,
}
struct Slot {
    name: String,
    choices: Vec<Option<Part>>,
}
struct Group {
    key: String,
    character: String,
    label: String,
    base: Part,
    slots: Vec<Slot>,
}
struct Builder {
    character: String,
    label: String,
    base: Part,
    rows: Vec<BTreeMap<String, Part>>,
    seen: BTreeSet<String>,
}
#[derive(Default)]
struct Images {
    clock: u64,
    bytes: usize,
    entries: HashMap<String, (Arc<Frame>, u64)>,
}
#[derive(Default)]
pub struct Sprites {
    groups: BTreeMap<String, Group>,
    pub problems: BTreeSet<String>,
    images: Mutex<Images>,
    pub records: usize,
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key).and_then(Value::text).with_context(|| format!("missing sprite {key}"))
}
fn part(c: &Catalog, positions: &Value, head: &str, folder: &str, file: &str, png_positions: &mut BTreeMap<String, (i32, i32)>) -> Result<Part> {
    let path = format!("{folder}{file}.png");
    let member = c.resolve(&path)?;
    let (x, y) = if let Some(p) = positions.get(head).and_then(|v| v.get(file)) {
        ensure!(p.get("ani").is_none() && p.get("clip").is_none(), "animated/cropped fgpos needs dedicated support: {file}");
        let coordinate = |key| -> Result<i32> {
            let n = p.get(key).and_then(Value::int).context("sprite coordinate missing")?;
            ensure!((-32768..=32768).contains(&n), "sprite coordinate too large");
            Ok(n as i32)
        };
        (coordinate("x")?, coordinate("y")?)
    } else if let Some(pos) = png_positions.get(&path) {
        *pos
    } else {
        let pos = crate::png_position::read(&mut *member.stream()?).with_context(|| format!("PNG position {path}"))?;
        png_positions.insert(path.clone(), pos);
        pos
    };
    Ok(Part { path, x, y })
}
fn caption(key: &str) -> String {
    match key {
        "face" => tr!("表情", "Expression").into(),
        "hoho" => tr!("脸颊", "Cheeks").into(),
        "brow" => tr!("眉毛", "Brows").into(),
        "eyes" => tr!("眼睛", "Eyes").into(),
        "lips" => tr!("嘴巴", "Mouth").into(),
        "bang" => tr!("刘海", "Bangs").into(),
        n => n.strip_prefix("file").map_or_else(|| n.to_owned(), |s| trf!("部件 {s}", "Part {s}")),
    }
}
impl Sprites {
    pub fn load(c: &Catalog, task: &Task) -> Result<Self> {
        let mut out = Self::default();
        if c.resolve("system/table/list_windows.tbl").is_err() {
            return Ok(out);
        }
        let bytes = c.read("system/table/list_windows.tbl", task)?;
        let source = std::str::from_utf8(&bytes)?;
        let positions = lua::assignment(source, "fgpos")?.unwrap_or_else(|| Value::Table(Vec::new()));
        let Some(ids) = lua::assignment(source, "fgid")? else { return Ok(out) };
        let mpath = lua::assignment(source, "mpath")?.context("image path mapping missing")?;
        ensure!(mpath.get("image").and_then(|v| v.get("fg")).and_then(Value::text) == Some("fg"), "unsupported sprite path mapping");
        let mut slots: Vec<_> = ids
            .fields()
            .context("fgid must be a table")?
            .iter()
            .filter_map(|(k, v)| Some((v.int()?, k.as_ref()?.clone())))
            .filter(|(id, key)| *id > 0 && key != "file")
            .collect();
        slots.sort();
        let mut builders = BTreeMap::<String, Builder>::new();
        let mut png_positions = BTreeMap::new();
        let mut scripts: Vec<_> = c.names().filter(|n| n.starts_with("script/") && n.ends_with(".ast")).map(str::to_owned).collect();
        scripts.sort();
        task.stage("读取立绘组合", scripts.len() as u64);
        for name in scripts {
            task.check()?;
            let data = c.read(&name, task)?;
            let source = vnab_core::encoding::decode(&data, vnab_core::encoding::Codepage::Utf8);
            let records = match lua::commands(&source, "fg") {
                Ok(v) => v,
                Err(e) => {
                    out.problems.insert(format!("{name}: {e:#}"));
                    task.advance(1);
                    continue;
                }
            };
            for record in records {
                task.check()?;
                if !matches!(record.get("mode").and_then(Value::int), Some(2 | 3)) || record.get("file").is_none() {
                    continue;
                }
                out.records += 1;
                let result = (|| -> Result<()> {
                    let head = text(&record, "head")?;
                    let path = text(&record, "path")?;
                    let suffix = path.strip_prefix(":fg/").context("unsupported sprite namespace")?;
                    ensure!(!suffix.contains("..") && !suffix.contains('\\') && suffix.ends_with('/'), "unsafe sprite path");
                    let folder = format!("image/fg/{suffix}");
                    let file = text(&record, "file")?;
                    ensure!(record.get("clip").is_none(), "script-defined sprite crop requires explicit support");
                    let base = part(c, &positions, head, &folder, file, &mut png_positions)?;
                    let mut row = BTreeMap::new();
                    for (_, key) in &slots {
                        if let Some(value) = record.get(key) {
                            let file = value.text().with_context(|| format!("non-literal sprite part {key}"))?;
                            row.insert(key.clone(), part(c, &positions, head, &folder, file, &mut png_positions)?);
                        }
                    }
                    let signature = format!("{row:?}");
                    let group = builders.entry(format!("{head}|{}", base.path)).or_insert_with(|| Builder {
                        character: record.get("ch_origin").and_then(Value::text).or_else(|| record.get("ch").and_then(Value::text)).unwrap_or(head).into(),
                        label: file.into(),
                        base,
                        rows: Vec::new(),
                        seen: BTreeSet::new(),
                    });
                    if group.seen.insert(signature) {
                        group.rows.push(row);
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    out.problems.insert(format!("{name}: {e:#}"));
                }
            }
            task.advance(1);
        }
        for (identity, builder) in builders {
            let mut stamp = vnab_core::cache::Stamp::new("artemis-sprite", 1);
            stamp.path(&c.root);
            stamp.str(&identity);
            let key = format!("sprite:{}", stamp.finish_hex());
            let mut choices = Vec::new();
            for (_, name) in &slots {
                if !builder.rows.iter().any(|r| r.contains_key(name)) {
                    continue;
                }
                let mut options = Vec::new();
                for row in &builder.rows {
                    let option = row.get(name).cloned();
                    if !options.contains(&option) {
                        options.push(option)
                    }
                }
                choices.push(Slot { name: name.clone(), choices: options });
            }
            out.groups.insert(key.clone(), Group { key, character: builder.character, label: builder.label, base: builder.base, slots: choices });
        }
        Ok(out)
    }
    pub fn index(&self) -> Vec<GalleryGroup> {
        let mut groups = BTreeMap::<String, Vec<GalleryItem>>::new();
        for g in self.groups.values() {
            groups.entry(g.character.clone()).or_default().push(GalleryItem::new(&g.key, &g.label, Some(1)));
        }
        groups
            .into_iter()
            .map(|(name, mut items)| {
                items.sort_by(|a, b| a.label.cmp(&b.label));
                GalleryGroup { name, shelf: Shelf::Sprite, items }
            })
            .collect()
    }
    pub fn has(&self, key: &str) -> bool {
        self.groups.contains_key(key)
    }
    fn scope(g: &Group) -> String {
        let mut s = vnab_core::cache::Stamp::new("artemis-sprite-choices", 1);
        s.str(&format!("{:?}", g.slots.iter().map(|s| (&s.name, &s.choices)).collect::<Vec<_>>()));
        format!("{}:{}", g.key, s.finish_hex())
    }
    pub fn facets(&self, item: &str) -> Vec<Facet> {
        let Some(g) = self.groups.get(item) else { return Vec::new() };
        let scope = Self::scope(g);
        g.slots
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                (
                    format!("{scope}/{i}"),
                    caption(&slot.name),
                    slot.choices
                        .iter()
                        .enumerate()
                        .map(|(n, p)| {
                            (
                                n.to_string(),
                                p.as_ref().map_or_else(
                                    || tr!("不显示", "Hidden").into(),
                                    |p| p.path.rsplit('/').next().unwrap_or(&p.path).trim_end_matches(".png").to_owned(),
                                ),
                            )
                        })
                        .collect(),
                )
            })
            .collect()
    }
    pub fn variants(&self, item: &str, saved: &BTreeMap<String, String>) -> Vec<(String, String)> {
        let Some(g) = self.groups.get(item) else { return Vec::new() };
        let scope = Self::scope(g);
        let choices = g
            .slots
            .iter()
            .enumerate()
            .map(|(i, s)| saved.get(&format!("{scope}/{i}")).and_then(|s| s.parse::<usize>().ok()).filter(|&n| n < s.choices.len()).unwrap_or(0).to_string())
            .collect::<Vec<_>>()
            .join(",");
        vec![(format!("parts:{choices}"), tr!("当前组合", "Current composition").into())]
    }
    fn selected<'a>(&'a self, item: &str, variant: &str) -> Result<(&'a Group, Vec<&'a Part>)> {
        let g = self.groups.get(item).context("unknown sprite")?;
        let ids: Vec<usize> = if variant == "0" {
            vec![0; g.slots.len()]
        } else {
            let key = variant.strip_prefix("parts:").context("invalid sprite variant")?;
            if key.is_empty() { Vec::new() } else { key.split(',').take(g.slots.len() + 1).map(str::parse).collect::<std::result::Result<_, _>>()? }
        };
        ensure!(ids.len() == g.slots.len(), "wrong sprite part count");
        let mut parts = vec![&g.base];
        for (s, n) in g.slots.iter().zip(ids) {
            if let Some(p) = s.choices.get(n).context("invalid sprite part index")? {
                parts.push(p)
            }
        }
        Ok((g, parts))
    }
    fn image(&self, c: &Catalog, p: &Part, task: &Task) -> Result<Arc<Frame>> {
        let key = c.resolve(&p.path)?.stamp()?;
        {
            let mut cache = self.images.lock().map_err(|_| anyhow::anyhow!("sprite cache poisoned"))?;
            cache.clock += 1;
            let tick = cache.clock;
            if let Some((im, t)) = cache.entries.get_mut(&key) {
                *t = tick;
                return Ok(im.clone());
            }
        }
        let im = Arc::new(crate::game::frame(&c.read(&p.path, task)?)?);
        let bytes = im.pixels.len();
        if bytes <= 128 << 20 {
            let mut cache = self.images.lock().map_err(|_| anyhow::anyhow!("sprite cache poisoned"))?;
            if let Some((cached, _)) = cache.entries.get(&key) {
                return Ok(cached.clone());
            }
            while cache.bytes + bytes > 128 << 20 || cache.entries.len() >= 16 {
                let Some(old) = cache.entries.iter().min_by_key(|(_, (_, tick))| *tick).map(|(k, _)| k.clone()) else { break };
                if let Some((old, _)) = cache.entries.remove(&old) {
                    cache.bytes -= old.pixels.len();
                }
            }
            cache.clock += 1;
            let tick = cache.clock;
            cache.bytes += bytes;
            cache.entries.insert(key, (im.clone(), tick));
        }
        Ok(im)
    }
    pub fn render(&self, c: &Catalog, item: &str, variant: &str, task: &Task) -> Result<Frame> {
        let (g, parts) = self.selected(item, variant)?;
        let mut images = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1) = (0i64, 0i64, 0i64, 0i64);
        for p in parts {
            task.check()?;
            let im = self.image(c, p, task)?;
            let x = i64::from(p.x - g.base.x);
            let y = i64::from(p.y - g.base.y);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + i64::from(im.width));
            y1 = y1.max(y + i64::from(im.height));
            images.push((p, im));
        }
        ensure!(x1 > x0 && y1 > y0 && (x1 - x0) * (y1 - y0) <= 64 * 1024 * 1024, "sprite canvas exceeds limit");
        let mut frame =
            Frame { width: (x1 - x0) as u32, height: (y1 - y0) as u32, channels: 4, pixels: vec![0; ((x1 - x0) * (y1 - y0) * 4) as usize], delay_ms: 0 };
        for (p, im) in images {
            crate::ipt::blit(&mut frame, &im, (i64::from(p.x - g.base.x) - x0) as i32, (i64::from(p.y - g.base.y) - y0) as i32);
        }
        Ok(frame)
    }
    pub fn info(&self, c: &Catalog, item: &str, variant: &str) -> Result<GalleryInfo> {
        let (g, parts) = self.selected(item, variant)?;
        let mut layers = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1) = (0i32, 0i32, 0i32, 0i32);
        for p in parts {
            let mut h = [0u8; 24];
            c.resolve(&p.path)?.stream()?.read_exact(&mut h)?;
            ensure!(&h[..8] == b"\x89PNG\r\n\x1a\n", "sprite is not PNG");
            let w = u32::from_be_bytes(h[16..20].try_into()?);
            let ht = u32::from_be_bytes(h[20..24].try_into()?);
            ensure!(w > 0 && ht > 0 && w <= 32768 && ht <= 32768, "invalid sprite size");
            let x = p.x - g.base.x;
            let y = p.y - g.base.y;
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + w as i32);
            y1 = y1.max(y + ht as i32);
            layers.push(GalleryLayer {
                name: p.path.rsplit('/').next().unwrap_or(&p.path).into(),
                offset: (x, y),
                size: (w, ht),
                source: p.path.clone(),
                ..Default::default()
            });
        }
        ensure!(i64::from(x1 - x0) * i64::from(y1 - y0) <= 64 * 1024 * 1024, "sprite canvas exceeds limit");
        for layer in &mut layers {
            layer.offset.0 -= x0;
            layer.offset.1 -= y0;
        }
        Ok(GalleryInfo {
            group: g.character.clone(),
            kind: tr!("立绘组合", "Sprite composition").into(),
            canvas: ((x1 - x0) as u32, (y1 - y0) as u32),
            frames: 1,
            layers,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_offsets_slot_order_exclusive_choices_and_export_match() -> Result<()> {
        use vnab_core::engine::{Gallery, GalleryExport};
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(std::env::temp_dir().join(format!("vnab-artemis-sprite-{}", std::process::id())));
        let write = |name: &str, data: &[u8]| -> Result<()> {
            let p = root.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(p, data)?;
            Ok(())
        };
        write(
            "system/table/list_windows.tbl",
            br#"
init={mpath={image={fg='fg',cg='cg'}},fgid={file=0,file1=22,file2=21}}
fgpos={hero={body={x=-5,y=-5},a={x=-4,y=-5},b={x=-4,y=-5},under={x=-4,y=-5}}}
"#,
        )?;
        write(
            "script/a.ast",
            br#"ast={
{"fg",mode=3,head="hero",ch="Hero",path=":fg/hero/",file="body",file1="a",file2="under"},
{"fg",mode=3,head="hero",ch="Hero",path=":fg/hero/",file="body",file1="b"},
{"fg",mode=1,file="portrait_only"}}
"#,
        )?;
        for (name, w, color) in [("body", 3, [9, 9, 9, 255]), ("a", 1, [255, 0, 0, 255]), ("b", 1, [0, 255, 0, 255]), ("under", 1, [0, 0, 255, 255])] {
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(w, 1, image::Rgba(color)).write_to(&mut png, image::ImageFormat::Png)?;
            write(&format!("image/fg/hero/{name}.png"), png.get_ref())?;
        }
        let task = Task::silent();
        let lib = crate::gallery::Library::open(&root.0, &task)?;
        let item = lib.index().into_iter().find(|g| g.shelf == Shelf::Sprite).unwrap().items.remove(0);
        let facets = lib.facets(&item.key);
        assert_eq!(facets.len(), 2);
        assert!(facets[0].2[0].1.ends_with("under")); // numeric layer21 drawn first
        let mut saved = BTreeMap::new();
        let first = lib.render(&item.key, &lib.variants_with(&item.key, &saved)[0].0, &task)?.remove(0);
        assert_eq!(first.width, 3);
        assert_eq!(&first.pixels[4..8], &[255, 0, 0, 255]); // layer22 replaces layer21
        saved.insert(facets[1].0.clone(), "1".into());
        let variant = lib.variants_with(&item.key, &saved)[0].0.clone();
        let second = lib.render(&item.key, &variant, &task)?.remove(0);
        assert_eq!(&second.pixels[4..8], &[0, 255, 0, 255]);
        assert_eq!(&first.pixels[4..8], &[255, 0, 0, 255]); // cached body was not mutated
        saved.insert(facets[0].0.clone(), "1".into());
        assert!(lib.info(&item.key, &lib.variants_with(&item.key, &saved)[0].0).unwrap().layers.len() == 2);
        assert!(lib.render(&item.key, "parts:999,0", &task).is_err());
        let out = root.0.join("export");
        std::fs::create_dir_all(&out)?;
        assert_eq!(lib.export_with(&[(item.key, variant)], &out, &GalleryExport::default(), &task)?, 1);
        let exported = image::open(std::fs::read_dir(&out)?.next().unwrap()?.path())?.to_rgba8();
        assert_eq!(exported.as_raw(), &second.pixels);
        let config = std::fs::read_to_string(root.0.join("system/table/list_windows.tbl"))?.replace("file1=22,file2=21", "file1=21,file2=22");
        write("system/table/list_windows.tbl", config.as_bytes())?;
        let script = std::fs::read_to_string(root.0.join("script/a.ast"))?.replace("ch=\"Hero\"", "ch=\"Hero7\",ch_origin=\"Hero\"");
        write("script/a.ast", script.as_bytes())?;
        let updated = crate::gallery::Library::open(&root.0, &task)?;
        let group = updated.index().into_iter().find(|g| g.shelf == Shelf::Sprite).unwrap();
        assert_eq!(group.name, "Hero");
        let item = &group.items[0];
        let variant = &updated.variants(&item.key)[0].0;
        let frame = updated.render(&item.key, variant, &task)?.remove(0);
        assert_eq!(&frame.pixels[4..8], &[0, 0, 255, 255]);
        write("system/table/list_windows.tbl", b"init={mpath={image={fg='fg'}},fgid={file=0,file1=21,file2=22}};fgpos={hero={}}")?;
        let no_table = crate::gallery::Library::open(&root.0, &task)?;
        let item = &no_table.index().into_iter().find(|g| g.shelf == Shelf::Sprite).unwrap().items[0];
        let frame = no_table.render(&item.key, &no_table.variants(&item.key)[0].0, &task)?.remove(0);
        assert_eq!(&frame.pixels[..8], &[0, 0, 255, 255, 9, 9, 9, 255]);
        write("system/table/list_windows.tbl", b"init={mpath={image={fg='fg'}},fgid={file=0,file1=21,file2=22}}")?;
        let script = script.replace("ch_origin=\"Hero\"", "ch_origin=nil");
        write("script/a.ast", script.as_bytes())?;
        let png_only = crate::gallery::Library::open(&root.0, &task)?;
        let group = png_only.index().into_iter().find(|g| g.shelf == Shelf::Sprite).unwrap();
        assert_eq!(group.name, "Hero7");
        let item = &group.items[0];
        assert_eq!(png_only.render(&item.key, &png_only.variants(&item.key)[0].0, &task)?.remove(0).pixels, frame.pixels);
        Ok(())
    }
}
