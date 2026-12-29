//! Independent sinfo face axes through the existing Gallery facet protocol.
use super::*;
use vnab_core::engine::Facet;

impl Viewer {
    pub(super) fn face_source(&self, item: &str) -> Option<&Picture> {
        let p = self.item(item)?.1.pictures.first()?;
        match &p.shape {
            Shape::Stand { sinfo, .. } if sinfo.default_grouped_face().is_some() => Some(p),
            _ => None,
        }
    }

    fn face_scope(&self, item: &str) -> Option<String> {
        let Shape::Stand { at, dress, diff, sinfo, .. } = &self.face_source(item)?.shape else { return None };
        let archive = self.game.archives.get(at.0)?;
        let mut stamp = vnab_core::cache::Stamp::new("krkr-face-controls", 1);
        stamp.path(&self.game.root);
        stamp.path(&archive.path);
        stamp.str(&archive.entries.get(at.1)?.name);
        stamp.str(dress);
        stamp.str(diff);
        // Saved numeric choices are meaningful only for the same ordered options.
        for (name, options) in sinfo.face_group_options() {
            stamp.str(&name);
            stamp.u64(options.len() as u64);
            for option in options {
                stamp.str(&option);
            }
        }
        for preset in sinfo.face_presets() {
            stamp.str(&preset);
        }
        Some(format!("krkr-face:{}", stamp.finish_hex()))
    }

    pub(super) fn face_facets(&self, item: &str, saved: &BTreeMap<String, String>) -> Vec<Facet> {
        let Some(Picture { shape: Shape::Stand { sinfo, .. }, .. }) = self.face_source(item) else { return Vec::new() };
        let Some(scope) = self.face_scope(item) else { return Vec::new() };
        let mut out = Vec::new();
        let presets = sinfo.face_presets();
        if !presets.is_empty() {
            let key = format!("{scope}/preset");
            let mut choices = vec![("custom".into(), tr!("自由组合", "Custom").into())];
            choices.extend(presets.iter().enumerate().map(|(n, label)| (n.to_string(), label.clone())));
            let fixed = saved.get(&key).and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n < presets.len());
            out.push((key, tr!("表情方案", "Expression preset").into(), choices));
            if fixed {
                return out;
            }
        }
        for (g, (label, options)) in sinfo.face_group_options().into_iter().enumerate() {
            if options.is_empty() {
                continue;
            }
            out.push((format!("{scope}/{g}"), label, options.into_iter().enumerate().map(|(n, name)| (n.to_string(), name)).collect()));
        }
        out
    }

    pub(super) fn face_variants(&self, item: &str, saved: &BTreeMap<String, String>) -> Vec<(String, String)> {
        let Some(Picture { shape: Shape::Stand { sinfo, .. }, .. }) = self.face_source(item) else { return Vec::new() };
        let Some(scope) = self.face_scope(item) else { return Vec::new() };
        let presets = sinfo.face_presets();
        if let Some(n) = saved.get(&format!("{scope}/preset")).and_then(|s| s.parse::<usize>().ok())
            && let Some(label) = presets.get(n)
        {
            return vec![(format!("sinfo-preset:{n}"), label.clone())];
        }
        let mut indices = Vec::new();
        let mut labels = Vec::new();
        for (g, (_, options)) in sinfo.face_group_options().iter().enumerate() {
            let n = saved.get(&format!("{scope}/{g}")).and_then(|v| v.parse::<usize>().ok()).filter(|&n| n < options.len()).unwrap_or(0);
            indices.push(n.to_string());
            if let Some(name) = options.get(n) {
                labels.push(name.clone());
            }
        }
        vec![(format!("sinfo:{}", indices.join(",")), labels.join(" · "))]
    }

    pub(super) fn face_picture(&self, item: &str, variant: &str) -> Result<(&Group, &Item, Picture)> {
        let (group, entry) = self.item(item).context("unknown face item")?;
        let mut picture = self.face_source(item).context("item has no face groups")?.clone();
        let Shape::Stand { sinfo, face, .. } = &mut picture.shape else { anyhow::bail!("item has no face groups") };
        *face = if let Some(n) = variant.strip_prefix("sinfo-preset:") {
            sinfo.selected_face_preset(n.parse()?).context("unknown expression preset")?
        } else {
            let count = sinfo.face_group_options().len();
            let choices: Vec<usize> = variant
                .strip_prefix("sinfo:")
                .context("invalid expression key")?
                .split(',')
                .take(count + 1)
                .map(str::parse)
                .collect::<std::result::Result<_, _>>()?;
            sinfo.selected_grouped_face(&choices)?
        };
        let mut stamp = vnab_core::cache::Stamp::new("krkr-face-image", 1);
        stamp.str(variant);
        picture.name = format!("{}-{}", tr!("组合", "Combination"), stamp.finish_hex());
        Ok((group, entry, picture))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_render_and_export_exact_selection_and_preserve_presets() -> Result<()> {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = crate::samples::TempDir::new("face-controls");
        let table = "#layer_type\tname\tleft\ttop\twidth\theight\ttype\topacity\tvisible\tlayer_id\tgroup_layer_id\n\t\t\t\t2\t1\n0\tsmile\t1\t0\t1\t1\t13\t255\t0\t5\t\n0\tquiet\t1\t0\t1\t1\t13\t255\t0\t4\t\n0\tclosed\t0\t0\t1\t1\t13\t255\t0\t3\t\n0\topen\t0\t0\t1\t1\t13\t255\t0\t2\t\n0\tbody\t0\t0\t2\t1\t13\t255\t1\t1\t\n";
        let info = "dress\td\tdiff\tp\tbody\ndress\td\tdiff\tq\tdummy\nfacegroup\tunused\nfacegroup\teye\nfacegroup\tmouth\nfgname\teye1\topen\nfgname\teye2\tclosed\nfgname\tmouth1\tquiet\nfgname\tmouth2\tsmile\nfgname\teye0\tdummy\nfgname\tmouth0\tdummy\nface\tnormal\topen\nface\tnormal\tquiet\nfgalias\thappy\teye2\tmouth2\n";
        let png = |width, rgba: Vec<u8>| images::to_png(&Image { width, height: 1, rgba });
        let body = png(2, [0, 0, 0, 255].repeat(2))?;
        let red = png(1, vec![255, 0, 0, 255])?;
        let green = png(1, vec![0, 255, 0, 255])?;
        let blue = png(1, vec![0, 0, 255, 255])?;
        let yellow = png(1, vec![255, 255, 0, 255])?;
        crate::xp3::tests::create(
            &[
                ("hero.stand", br#"[%["filename"=>"hero"]]"#, false),
                ("hero.sinfo", info.as_bytes(), false),
                ("hero.txt", table.as_bytes(), false),
                ("hero_1.png", &body, false),
                ("hero_2.png", &red, false),
                ("hero_3.png", &green, false),
                ("hero_4.png", &blue, false),
                ("hero_5.png", &yellow, false),
            ],
            &crate::keys::Scheme::Plain,
            &dir.0.join("fgimage.xp3"),
        );
        let game = Arc::new(Game::open(Some(dir.0.clone()), None)?);
        let viewer = Viewer::new(&game)?;
        let index = viewer.index();
        let items: Vec<_> = index.iter().flat_map(|g| &g.items).filter(|i| i.label.contains("hero")).collect();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.count == Some(1)));
        let key = &items[0].key;
        let facets = viewer.facets(key);
        assert_eq!(facets.len(), 3); // preset + eye + mouth; empty group is not shown
        let mut selected = BTreeMap::new();
        selected.insert(facets[1].0.clone(), "1".into());
        selected.insert(facets[2].0.clone(), "1".into());
        let chosen = viewer.variants_with(key, &selected);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].0, "sinfo:0,1,1");
        let defaults = viewer.variants(key);
        assert_eq!(defaults[0].0, "sinfo:0,0,0");
        let task = Task::silent();
        let image = viewer.render(key, &chosen[0].0, &task)?.remove(0);
        assert_eq!(image.pixels, [0, 255, 0, 255, 255, 255, 0, 255]);
        assert_ne!(viewer.render(key, &defaults[0].0, &task)?[0].pixels, image.pixels);
        assert_eq!(viewer.layered(key, &chosen[0].0)?.unwrap().composite.pixels, image.pixels);
        assert!(viewer.info(key, &chosen[0].0).is_some());
        assert_eq!(viewer.render(key, "0", &task)?[0].pixels, viewer.render(key, &defaults[0].0, &task)?[0].pixels);
        for bad in ["sinfo:0,0", "sinfo:0,0,999", "sinfo:1,0,0", "sinfo:0,0,0,0", "sinfo-preset:99"] {
            assert!(viewer.render(key, bad, &task).is_err(), "{bad}");
        }
        let other = &items[1].key;
        let hidden = "sinfo:0,2,2";
        assert!(viewer.render(other, hidden, &task)?[0].pixels.iter().all(|&b| b == 0));
        assert!(viewer.info(other, hidden).is_some_and(|i| i.problem.is_none()));
        assert_ne!(viewer.facets(other)[1].0, facets[1].0);
        assert_eq!(viewer.variants_with(other, &selected), viewer.variants(other));
        selected.insert(facets[1].0.clone(), "999".into());
        assert_eq!(viewer.variants_with(key, &selected)[0].0, "sinfo:0,0,1");
        selected.insert(facets[0].0.clone(), "1".into());
        assert_eq!(viewer.facets_with(key, &selected).len(), 1);
        let preset = viewer.variants_with(key, &selected);
        assert_eq!(viewer.render(key, &preset[0].0, &task)?[0].pixels, image.pixels);
        selected.insert(facets[0].0.clone(), "custom".into());
        assert_eq!(viewer.facets_with(key, &selected).len(), 3);
        let reloaded = Viewer::new(&game)?;
        assert_eq!(reloaded.variants_with(key, &selected), viewer.variants_with(key, &selected));
        let out = crate::samples::TempDir::new("face-controls-export");
        assert_eq!(viewer.export(&[(key.clone(), chosen[0].0.clone()), (key.clone(), defaults[0].0.clone())], &out.0, &task)?, 2);
        let files = vnab_core::workplace::files_under(&out.0)?;
        assert_eq!(files.len(), 2);
        let pixels: Vec<_> = files.iter().map(|p| images::decode(&std::fs::read(out.0.join(p)).unwrap()).unwrap().rgba).collect();
        assert!(pixels.contains(&image.pixels));
        assert!(pixels.contains(&viewer.render(key, &defaults[0].0, &task)?[0].pixels));
        Ok(())
    }
}
