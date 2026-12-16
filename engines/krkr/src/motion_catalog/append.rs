//! KAGEX ForeachAppendFileList：基础表后读取已挂载追加编号，存在 _patch 时替换同编号表。
use std::collections::BTreeSet;

use anyhow::Result;

use crate::game::{Game, leaf_of};

#[derive(Default)]
pub(super) struct Rules {
    ids: BTreeSet<u32>,
}

fn suffix(stem: &str) -> Option<(&str, u32)> {
    let stem = stem.strip_suffix("_patch").unwrap_or(stem);
    let (base, number) = stem.rsplit_once('_')?;
    if base.is_empty() || number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let id: u32 = number.parse().ok()?;
    (id <= 999 && number == id.to_string()).then_some((base, id))
}

impl Rules {
    pub fn load(game: &Game) -> Result<Self> {
        let Some((a, i)) = game.find("append_init.tjs") else { return Ok(Self::default()) };
        let bytes = game.archive(a)?.read(i)?;
        // 检查本游戏实际的追加表机制；不按文件名猜测所有游戏都支持数字后缀。
        let marker: Vec<u8> = "ForeachAppendFileList".encode_utf16().flat_map(u16::to_le_bytes).collect();
        if !bytes.windows(marker.len()).any(|v| v == marker) && !bytes.windows(b"ForeachAppendFileList".len()).any(|v| v == b"ForeachAppendFileList") {
            return Ok(Self::default());
        }
        let ids = game
            .members()
            .into_iter()
            .filter_map(|(path, (a, _))| {
                if super::ext(path) != "tjs" || game.mounted_at(a).is_none() {
                    return None;
                }
                let (base, id) = suffix(super::stem(path))?;
                (base == "append_setup").then_some(id)
            })
            .collect();
        Ok(Self { ids })
    }

    pub fn is_fragment(&self, game: &Game, path: &str) -> bool {
        suffix(super::stem(path)).is_some_and(|(base, id)| self.ids.contains(&id) && game.find(&format!("{base}.mstand")).is_some())
    }

    pub fn sources(&self, game: &Game, name: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if let Some(at) = game.find(name) {
            out.push(at);
        }
        let name = leaf_of(name);
        let Some((base, ext)) = name.rsplit_once('.') else { return out };
        for id in &self.ids {
            // 驱动先要求基础编号表存在，之后才检查同编号修订表。
            if let Some(at) = game.find(&format!("{base}_{id}.{ext}")) {
                let at = game.find(&format!("{base}_{id}_patch.{ext}")).unwrap_or(at);
                if !out.contains(&at) {
                    out.push(at);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_suffix_does_not_strip_arbitrary_character_names() {
        assert_eq!(suffix("ふかみ_3"), Some(("ふかみ", 3)));
        assert_eq!(suffix("ふかみ_10_patch"), Some(("ふかみ", 10)));
        assert_eq!(suffix("cglist_0"), Some(("cglist", 0)));
        assert_eq!(suffix("ふかみ_私服a"), None);
        assert_eq!(suffix("ふかみ_03"), None);
        assert_eq!(suffix("ふかみ_1000"), None);
    }
}
