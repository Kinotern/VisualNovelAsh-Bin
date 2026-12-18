//! 引擎用不用一个文件。
//!
//! **引用**：只说引擎的查找规则能确定的（[`crate::merged`]）——
//! - 不属于 startup.xml 任何类别的封包里的成员：引擎按虚拟路径找不到它们 → 未引用；
//! - 有 update 的那一份（同名的补丁包、散文件优先）、低编号补丁包里被高编号补丁包盖住的 → 未引用；
//! - 其余是引擎找得到的，但有没有脚本真的用到算不出（脚本里的资源名多是运行时拼出来的），不标（Unknown），不猜。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use vnab_core::browse::{Loc, Media, Refs, Tag};

use crate::merged::{Merged, Src};

/// 浏览模型里一个位置的键（小写规范化，兼容 Windows 路径大小写）：成员 `封包路径#下标`，散文件是路径。
#[must_use]
pub fn member_key(archive: &Path, index: usize) -> String {
    format!("{}#{index}", archive.display()).to_lowercase()
}

/// 按扩展名看是什么（列表用，不读内容）。
#[must_use]
pub fn media_of(name: &str) -> Media {
    match crate::game::ext_of(name).as_str() {
        "hg2" | "hg3" | "png" | "jpg" | "jpeg" | "bmp" => Media::Image,
        "ogg" | "wav" => Media::Audio,
        "mpg" | "mpeg" | "m1v" | "wmv" | "avi" | "mp4" | "m4v" | "mkv" | "webm" | "ogv" | "mov" | "flv" => Media::Video,
        "cst" | "kcs" | "anm" | "fes" => Media::Script,
        "qdb" | "set" | "kx2" | "lpb" | "lv" | "tag" => Media::Data,
        "psz" => Media::Image,
        "csv" | "txt" | "xml" | "ini" | "toml" => Media::Text,
        "exe" | "dll" => Media::Binary,
        _ => Media::Unknown,
    }
}

/// 一个游戏的引用表：合并视图与每个位置的引用情况。
pub struct Index {
    pub merged: Arc<Merged>,
    refs: HashMap<String, Refs>,
}

impl Index {
    /// 合并视图建好后算；补丁包直接复用 `merged` 里已经打开的。
    #[must_use]
    pub fn build(merged: Arc<Merged>) -> Self {
        let mut refs: HashMap<String, Refs> = HashMap::new();
        let key = |s: &Src| match s {
            Src::Loose(p) => p.display().to_string().to_lowercase(),
            Src::Member(a, i) => member_key(&a.path, *i),
        };
        let mut winners = std::collections::HashSet::new();
        for f in &merged.files {
            winners.insert(key(&f.src));
            if f.extra {
                refs.insert(key(&f.src), Refs::Unused);
            }
            for o in &f.over {
                refs.insert(key(o), Refs::Unused);
            }
        }
        // 低编号补丁包里、被高编号补丁包盖住的（复用 merged 已打开的补丁包）。
        for a in &merged.patch_archives {
            for i in 0..a.archive.entries.len() {
                let k = member_key(&a.path, i);
                if !winners.contains(&k) {
                    refs.insert(k, Refs::Unused);
                }
            }
        }
        Self { merged, refs }
    }

    /// 游戏目录的合并视图和引用表。
    pub fn open(root: &Path, task: &vnab_core::Task) -> Result<Self> {
        let table = crate::game::load_vpaths(root)?;
        let merged = Arc::new(Merged::build(root, &table, task)?);
        Ok(Self::build(merged))
    }

    /// 一个位置的引用情况（键见 [`member_key`]）。
    #[must_use]
    pub fn refs(&self, key: &str) -> Refs {
        self.refs.get(&key.to_lowercase()).copied().unwrap_or_default()
    }

    /// 列表里一项的标记：内容种类（按名字）、引用与 update 来源。
    #[must_use]
    pub fn tag(&self, loc: &Loc, name: &str) -> Tag {
        let k = loc.key();
        let mut tag = Tag::media(media_of(name)).refs(self.refs(&k));
        if let Some((_, base)) = self.merged.overridden_base(loc) {
            let same = self.merged.update_same_as_base(loc).unwrap_or(false);
            let upd = trf!("覆盖 {base} 中的同名成员", "overrides same-name member in {base}");
            tag.origin = Some(vnab_core::browse::Origin::update(upd, same));
        }
        tag
    }
}

#[cfg(test)]
mod tests {
    /// update 覆盖的条目：改动过标 `update`，与原版内容一致标 `update · 同原版`（`is_update_same() == true`）。
    #[test]
    fn update_badge_distinguishes_modified_and_identical() {
        let tmp = crate::samples::temp_dir("cs-update-same");
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00></INT></document>",
        )
        .unwrap();
        let kif = |m: &[(&str, &[u8])]| {
            let m: Vec<(String, Vec<u8>)> = m.iter().map(|(n, b)| ((*n).to_owned(), b.to_vec())).collect();
            crate::int::Archive::build(&m, crate::int::Layout::Plain, None).unwrap()
        };
        std::fs::write(root.join("image.int"), kif(&[("mod.hg3", b"orig"), ("same.hg3", b"ident"), ("base.hg3", b"only")])).unwrap();
        std::fs::write(root.join("update01.int"), kif(&[("mod.hg3", b"changed!"), ("same.hg3", b"ident")])).unwrap();
        let index = super::Index::open(&root, &vnab_core::Task::silent()).unwrap();
        let find_loc = |name: &str| index.merged.files.iter().find(|f| f.name == name).unwrap().src.loc();

        // 改动过的覆盖：origin = "update"，is_update_same == false
        let mod_loc = find_loc("mod.hg3");
        assert_eq!(index.merged.update_same_as_base(&mod_loc), Some(false));
        let mod_origin = index.tag(&mod_loc, "mod.hg3").origin.unwrap();
        assert_eq!(mod_origin.label, "update");
        assert!(!mod_origin.is_update_same());

        // 与原版内容一致的覆盖：is_update_same == true
        let same_loc = find_loc("same.hg3");
        assert_eq!(index.merged.update_same_as_base(&same_loc), Some(true));
        let same_origin = index.tag(&same_loc, "same.hg3").origin.unwrap();
        assert!(same_origin.is_update_same(), "{}", same_origin.label);

        // 未被覆盖的原版成员：无 update 来源
        let base_loc = find_loc("base.hg3");
        assert_eq!(index.merged.update_same_as_base(&base_loc), None);
        assert!(index.tag(&base_loc, "base.hg3").origin.is_none());
    }
}
