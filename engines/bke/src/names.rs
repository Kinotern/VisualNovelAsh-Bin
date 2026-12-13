//! Recover names by matching candidates against archive hashes; never invent names.
use anyhow::Result;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use vnab_core::Task;

pub fn normalize(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}
pub fn hash(path: &str) -> u32 {
    if path.is_empty() {
        return 0;
    }
    normalize(path).encode_utf16().fold(0x811c9dc5u32, |h, u| (h ^ u32::from(u)).wrapping_mul(0x01000193))
}
pub fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 240
        && !path.starts_with('/')
        && !path.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c))
        && path.split('/').all(|s| !matches!(s, "" | "." | ".."))
}

#[derive(Default)]
pub struct Names {
    pub matches: BTreeMap<u32, BTreeSet<String>>,
}
impl Names {
    pub fn unique(&self, id: u32) -> Option<&str> {
        self.matches.get(&id).filter(|v| v.len() == 1)?.first().map(String::as_str)
    }
    pub fn recover(texts: &[String], ids: &HashSet<u32>, task: &Task) -> Result<Self> {
        let regex = Regex::new(r"[A-Za-z0-9_./\\@-]{2,160}")?;
        let mut tokens: BTreeSet<String> =
            ["main", "config", "macro", "settings", "inputname", "cglist", "cgmode", "bgmlist", "bgmmode", "endlist", "default", "SourceHanSansCN-Normal"]
                .into_iter()
                .map(normalize)
                .collect();
        tokens.extend(include_str!("../data/nvl-template-images.txt").lines().filter(|s| !s.starts_with('#')).map(normalize));
        for text in texts {
            task.check()?;
            tokens.extend(regex.find_iter(text).map(|m| normalize(m.as_str())));
            if tokens.len() > 30_000 {
                break;
            }
        }
        let original: Vec<_> = tokens.iter().cloned().collect();
        for token in original {
            let basename = token.rsplit('/').next().unwrap_or(&token);
            tokens.insert(basename.to_owned());
            let stem = basename.rsplit_once('.').map_or(basename, |(s, _)| s);
            // NVL map backgrounds commonly use <panel>_bgd while the table is <panel>.map.
            // This only produces a candidate; it is never accepted without a real archive hash.
            if let Some(panel) = stem.strip_suffix("_bgd") {
                tokens.insert(panel.to_owned());
            }
            if let Some(base) = token.strip_suffix(".bkscr") {
                tokens.insert(format!("{base}.bkbin"));
            }
        }
        const PREFIXES: &[&str] = &[
            "",
            "data/",
            "data/bgimage/",
            "data/fgimage/",
            "data/image/",
            "data/others/",
            "data/rule/",
            "data/face/",
            "data/map/",
            "data/bgm/",
            "data/voice/",
            "data/sound/",
            "data/scenario/",
            "data/nvl/",
            "data/macro/",
        ];
        const SUFFIXES: &[&str] = &[
            "", ".png", ".jpg", ".jpeg", ".bmp", ".ogg", ".mp3", ".wav", ".bkscr", ".bkbin", ".bkpsr", ".csv", ".map", ".edu", ".tjs", ".txt", ".otf", ".ttf",
            ".ttc",
        ];
        let mut out = Self::default();
        task.stage(tr!("恢复资源名称", "Recovering resource names"), tokens.len() as u64);
        for token in tokens {
            task.check()?;
            for prefix in PREFIXES {
                for suffix in SUFFIXES {
                    let candidate = format!("{prefix}{token}{suffix}");
                    if !safe(&candidate) {
                        continue;
                    }
                    let h = hash(&candidate);
                    if ids.contains(&h) {
                        out.matches.entry(h).or_default().insert(candidate);
                    }
                }
            }
            task.advance(1);
        }
        task.end_quiet();
        out.expand_families(texts, ids, task)?;
        Ok(out)
    }
    fn expand_families(&mut self, texts: &[String], ids: &HashSet<u32>, task: &Task) -> Result<()> {
        let number = Regex::new(r"[0-9]{1,3}")?;
        let mut candidates = BTreeSet::new();
        let mut module_dirs = BTreeSet::new();
        let mut script_stems = BTreeSet::new();
        for path in self.matches.values().flatten() {
            let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
            if let Some(stem) = file.strip_suffix(".bkbin") {
                if stem.starts_with("macro_") {
                    module_dirs.insert(dir.to_owned());
                } else {
                    script_stems.insert(stem.to_owned());
                }
            }
        }
        for dir in module_dirs {
            for stem in &script_stems {
                candidates.insert(format!("{dir}/macro_{stem}.bkbin"));
            }
        }

        // Text editors/exporters may retain an original or backup beside a known table.
        for path in self.matches.values().flatten() {
            if matches!(path.rsplit('.').next(), Some("tjs" | "edu" | "map" | "bkpsr" | "bkscr" | "txt" | "csv" | "ini" | "json")) {
                for suffix in [".orig", ".bak"] {
                    candidates.insert(format!("{path}{suffix}"));
                }
            }
        }
        // Bounded sibling enumeration, seeded only by archive-verified media paths.
        for paths in self.matches.values() {
            for path in paths.iter().filter(|p| {
                p.ends_with(".png") || p.ends_with(".jpg") || p.ends_with(".bmp") || p.ends_with(".mp3") || p.ends_with(".ogg") || p.ends_with(".wav")
            }) {
                let audio = path.ends_with(".mp3") || path.ends_with(".ogg") || path.ends_with(".wav");
                if !audio {
                    if let Some((base, ext)) = path.rsplit_once('.') {
                        candidates.insert(format!("{base}_thum.{ext}"));
                    }
                }
                if path.starts_with("data/bgimage/") {
                    let (base, ext) = path.rsplit_once('.').unwrap();
                    candidates.insert(format!("{}_old.{ext}", base));
                    candidates.insert(format!("{}.{ext}", base.strip_suffix("_old").unwrap_or(base)));
                    for from in ["_dt", "_nt", "_nl", "_rn", "_ev"] {
                        if base.ends_with(from) {
                            for to in ["_dt", "_nt", "_nl", "_rn", "_ev", "_rn_ev"] {
                                candidates.insert(format!("{}{to}.{ext}", &base[..base.len() - from.len()]));
                            }
                        }
                    }
                }
                for m in number.find_iter(path) {
                    for n in 0..=if audio { 200 } else { 100 } {
                        candidates.insert(format!("{}{:0width$}{}", &path[..m.start()], n, &path[m.end()..], width = m.len()));
                    }
                }
            }
        }
        // Script-generated frame sequences, e.g. Animate("sunshine500a_a_" + i).
        let stem = Regex::new(r#"["']([A-Za-z][A-Za-z0-9_/]*_)["']"#)?;
        let mut stems = BTreeSet::new();
        for text in texts {
            task.check()?;
            for c in stem.captures_iter(text) {
                stems.insert(normalize(&c[1]));
            }
        }
        for stem in stems.into_iter().take(256) {
            for n in 0..=100 {
                for width in 1..=3 {
                    for dir in ["data/image/", "data/others/", "data/rule/"] {
                        for ext in ["png", "jpg"] {
                            candidates.insert(format!("{dir}{stem}{n:0width$}.{ext}"));
                        }
                    }
                }
            }
        }
        task.stage(tr!("核对同族素材", "Checking related assets"), candidates.len() as u64);
        for path in candidates {
            task.check()?;
            let id = hash(&path);
            if ids.contains(&id) && safe(&path) {
                self.matches.entry(id).or_default().insert(path);
            }
            task.advance(1);
        }
        task.end_quiet();
        Ok(())
    }
}

/// Printable strings from EXE data, with a hard byte budget supplied by the caller.
pub fn executable_strings(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in bytes.split(|b| !b.is_ascii_graphic() && *b != b' ') {
        if (4..=1024).contains(&chunk.len()) {
            out.push(String::from_utf8_lossy(chunk).into_owned());
        }
    }
    for alignment in [0, 1] {
        let mut current = String::new();
        for pair in bytes.get(alignment..).unwrap_or_default().chunks_exact(2) {
            let u = u16::from_le_bytes([pair[0], pair[1]]);
            if (32..127).contains(&u) {
                current.push(char::from_u32(u32::from(u)).unwrap_or(' '));
            } else {
                if (4..=1024).contains(&current.len()) {
                    out.push(std::mem::take(&mut current));
                }
                current.clear();
            }
            if current.len() > 1024 {
                current.clear();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audio_siblings_edu_and_map_background_stems_are_hash_checked() -> Result<()> {
        let names = ["data/voice/moli_105.mp3", "data/voice/molisp_09a.mp3", "data/map/end_sel.edu", "data/map/gaokaoadv.map"];
        let ids = names.iter().map(|s| hash(s)).chain([hash("data/voice/moli_104.mp3"), hash("data/voice/molisp_08a.mp3")]).collect();
        let text = vec![r#"vo storage=moli_104; vo storage=molisp_08a; edu storage=end_sel.edu; bgd=gaokaoadv_bgd"#.into()];
        let recovered = Names::recover(&text, &ids, &Task::silent())?;
        for name in names {
            assert_eq!(recovered.unique(hash(name)), Some(name));
        }
        assert!(!recovered.matches.contains_key(&hash("data/voice/moli_199.mp3")), "unindexed candidate leaked into names");
        assert!(crate::format::Kind::Text.accepts_name("data/map/end_sel.edu"));
        Ok(())
    }
    #[test]
    fn macro_module_siblings_follow_verified_script_stems() -> Result<()> {
        let paths = ["main.bkbin", "data/nvl/macro_history.bkbin", "data/nvl/macro_main.bkbin", "data/nvl/inputname.bkbin"];
        let ids = paths.iter().map(|p| hash(p)).collect();
        let recovered = Names::recover(&["main history macro_history".into()], &ids, &Task::silent())?;
        for path in paths {
            assert_eq!(recovered.unique(hash(path)), Some(path));
        }
        Ok(())
    }
    #[test]
    fn audio_names_with_sample_rate_marker_remain_intact() -> Result<()> {
        assert_eq!(hash("Data/sound/ThunderB@08.wav"), 0x25ba0f06);
        assert_eq!(hash("Data/sound/DownA@11.wav"), 0xd39533a9);
        let paths = ["data/sound/thunderb@08.wav", "data/sound/downa@11.wav"];
        let recovered = Names::recover(&["ThunderB@08.wav".into(), "DownA@11.wav".into()], &paths.iter().map(|s| hash(s)).collect(), &Task::silent())?;
        for path in paths {
            assert_eq!(recovered.unique(hash(path)), Some(path));
        }
        let actual = "data/sound/unlisted_sound@11.wav";
        let names = Names::recover(&["unlisted_sound@11.wav".into()], &HashSet::from([hash(actual)]), &Task::silent())?;
        assert_eq!(names.unique(hash(actual)), Some(actual));
        assert!(safe(actual));
        Ok(())
    }
    #[test]
    fn text_backup_suffix_is_recovered_without_accepting_other_media() -> Result<()> {
        let original = "data/map/end_sel.edu";
        let backup = "data/map/end_sel.edu.orig";
        assert_eq!(hash(backup), 0xdc798122);
        let recovered = Names::recover(&["end_sel.edu".into()], &HashSet::from([hash(original), hash(backup)]), &Task::silent())?;
        assert_eq!(recovered.unique(hash(backup)), Some(backup));
        assert!(crate::format::Kind::Text.accepts_name(backup));
        assert!(crate::format::Kind::Text.accepts_name("data/macro/setting.tjs.bak"));
        assert!(!crate::format::Kind::Text.accepts_name("data/image/image.png.orig"));
        assert!(!crate::format::Kind::Text.accepts_name("data/map/something.orig"));
        Ok(())
    }
    #[test]
    fn config_names_from_compiled_script_survive_recovery_and_type_filter() -> Result<()> {
        let id = hash("data/macro/setting.tjs");
        let texts = vec![r#"var path="Data/macro/";f.setting=evalFile((path+"setting.tjs"))"#.into()];
        let names = Names::recover(&texts, &HashSet::from([id]), &Task::silent())?;
        assert_eq!(names.unique(id), Some("data/macro/setting.tjs"));
        assert!(crate::format::Kind::Text.accepts_name(names.unique(id).unwrap()));
        Ok(())
    }
    #[test]
    fn matches_real_names_and_windows_normalization() {
        assert_eq!(hash("config.bkpsr"), 0xe1bfec11);
        assert_eq!(hash("Data\\macro\\CGList.txt"), 0xd1cf7c5b);
        assert_eq!(hash("main.bkbin"), 0x81a3587a);
        assert!(!safe("data/../../escape.png"));
        assert!(!safe("/root.png"));
        assert_eq!(hash(""), 0);
    }
}
