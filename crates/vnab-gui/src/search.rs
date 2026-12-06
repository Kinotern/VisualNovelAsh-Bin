//! 全局搜索（Ctrl+F）：薄封装 [`vnab_core::search`]，复用与 CLI 完全一致的双正则检索引擎，
//! 并接入 GUI 的目录缓存（[`crate::model::list`]）与排序规则（[`crate::nav::sort_items`]）。

use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::Game;

pub use vnab_core::search::{FileHits, Progress, Query, Start, Where, compile_query_regex, compile_target_regex, parse_hex, starts};
#[cfg(test)]
use vnab_core::search::{PreparedQuery, find_bytes, find_utf16le, text_patterns};

#[cfg(test)]
pub fn check_file(
    item: &vnab_core::browse::Item, game: Option<&Arc<dyn Game>>, settings: &vnab_core::browse::EngineSettings, q: &Query, task: &Task,
) -> Result<(Vec<Where>, usize)> {
    let read = match vnab_core::browse::setting_str(settings, "read_encoding", "") {
        "" => None,
        s => vnab_core::encoding::Codepage::parse(s).ok(),
    };
    let prepared = PreparedQuery::try_new(q, read)?;
    vnab_core::search::check_file_prepared(item, game, settings, &prepared, task)
}

/// 走一遍：容器列出来接着走，文件一个一个看；有命中的文件马上交给 `found`。出错的项记进任务（不中断）。
pub fn run(
    starts: Vec<Start>, game: Option<Arc<dyn Game>>, settings: &crate::settings::Settings, q: &Query, progress: &Progress, task: &Task,
    found: &dyn Fn(FileHits),
) -> Result<()> {
    let es = game.as_ref().map_or_else(|| settings.global(), |g| settings.engine(g.engine().id()));
    let g_list = game.clone();
    vnab_core::search::run_with_lister(
        starts,
        game,
        &es,
        q,
        progress,
        task,
        &|loc| {
            let (_, mut children) = crate::model::list(loc, g_list.clone(), settings, task)?;
            crate::nav::sort_items(&mut children, crate::settings::Sort::default());
            Ok(children)
        },
        found,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::browse::{Item, ItemKind, Loc, Tag};
    use vnab_core::encoding::Codepage;

    #[test]
    fn hex_and_bytes() {
        assert_eq!(parse_hex("4A 4b"), Some(vec![0x4A, 0x4B]));
        assert_eq!(parse_hex("0x4A,0x4B"), Some(vec![0x4A, 0x4B]));
        assert_eq!(parse_hex("4A4"), None);
        assert_eq!(parse_hex("zz"), None);
        assert_eq!(find_bytes(b"abcABCabc", b"abc", true, 10), (vec![0, 3, 6], 0));
        assert_eq!(find_bytes(b"abcABCabc", b"abc", false, 10), (vec![0, 6], 0));
        assert_eq!(find_bytes(b"aaaa", b"a", false, 2), (vec![0, 1], 2));
        let p = text_patterns("あ", None);
        assert!(p.iter().any(|(f, b)| f == "UTF-16LE" && b == &[0x42, 0x30]));
        assert!(p.iter().any(|(f, _)| f == "cp932"));
        assert_eq!(text_patterns("abc", Some(Codepage::Cp932)).len(), 2);
    }

    #[test]
    fn files_outside_games() {
        let dir = std::env::temp_dir().join(format!("vnab-gui-search-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("note.txt"), "Hello 世界").unwrap();
        std::fs::write(dir.join("data.bin"), [0u8, 0xDE, 0xAD, 0xBE, 0xEF]).unwrap();
        let s = crate::settings::Settings::default();
        let task = Task::silent();
        let progress = Progress::default();
        let start = |q: Query| {
            let hits = std::sync::Mutex::new(Vec::new());
            let item =
                Item { name: dir.display().to_string(), kind: ItemKind::Dir, size: 0, count: None, time: 0, loc: Loc::Path(dir.clone()), tag: Tag::default() };
            run(vec![Start { item, chain: vec![dir.display().to_string()] }], None, &s, &q, &progress, &task, &|f| hits.lock().unwrap().push(f)).unwrap();
            hits.into_inner().unwrap()
        };
        let found = start(Query { text: "世界".into(), ..Query::default() });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].chain.last().map(String::as_str), Some("note.txt"));
        assert!(found[0].hits.iter().any(|h| matches!(h, Where::Offset { offset: 6, form } if form == "UTF-8")));
        let found = start(Query { text: "de ad".into(), names: false, content: false, hex: true, case: false, ..Query::default() });
        assert!(matches!(found.as_slice(), [f] if f.hits == [Where::Offset { offset: 1, form: tr!("十六进制", "hex").into() }]));
        let found = start(Query { text: "NOTE".into(), names: true, content: false, hex: false, case: true, ..Query::default() });
        assert!(found.is_empty());

        let found = start(Query { text: r"hello\s+世.".into(), regex: true, names: false, content: true, ..Query::default() });
        assert_eq!(found.len(), 1);
        assert!(found[0].hits.iter().any(|h| matches!(h, Where::Line { line: 0, text } if text.contains("Hello 世界"))));

        let found =
            start(Query { text: ".".into(), regex: true, target: r"\.txt$".into(), target_regex: true, names: true, content: false, ..Query::default() });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].chain.last().map(String::as_str), Some("note.txt"));

        let found = start(Query { text: String::new(), target: r"sub/note\.txt$".into(), target_regex: true, ..Query::default() });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].hits, [Where::Name]);

        assert!(PreparedQuery::try_new(&Query { text: "[unclosed".into(), regex: true, ..Query::default() }, None).is_err());
        assert!(PreparedQuery::try_new(&Query { text: "a".into(), target: "(bad".into(), target_regex: true, ..Query::default() }, None).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp932_and_utf16le_case_fold_do_not_corrupt_multibyte_chars() {
        let dir = std::env::temp_dir().join(format!("vnab-gui-search-cp932-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sjis.bin");
        std::fs::write(&file, [0x81u8, 0x61]).unwrap();
        let item = Item { name: "sjis.bin".into(), kind: ItemKind::File, size: 2, count: None, time: 0, loc: Loc::Path(file), tag: Tag::default() };
        let q = Query { text: "、".into(), names: false, content: true, hex: false, case: false, ..Query::default() };
        let (hits, _) = check_file(&item, None, &vnab_core::browse::EngineSettings::new(), &q, &Task::silent()).unwrap();
        assert!(hits.is_empty(), "CP932 trail byte must not ASCII-fold: {hits:?}");

        let pat_cjk: Vec<u8> = "䄰".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let hay_cjk: Vec<u8> = "愰".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(find_utf16le(&hay_cjk, &pat_cjk, true, 10), (vec![], 0));
        let pat_mix: Vec<u8> = "HP回復".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let hay_mix: Vec<u8> = "hp回復".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(find_utf16le(&hay_mix, &pat_mix, true, 10), (vec![0], 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
