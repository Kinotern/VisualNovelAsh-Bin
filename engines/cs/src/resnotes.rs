//! 剧本反汇编里的资源出处注释：命令里写到的名字（`bg01a_111`、`A_HD_06H_001`、`ha01`、`HD_07`）
//! 在这个游戏里实际是哪个资源——按引擎找资源的方式（startup.xml 的类别：散文件目录优先，其次封包）找。
//!
//! ```text
//!     cmd bg 0 bg01a_111
//!     ; @resource bg01a_111 → image:bg01a_111.hg3（散文件 image\bg01a_111.hg3）
//!     cmd eg 1 ha01,1,1,3,2
//!     ; @resource ha01 → image:ha01_*（分槽图层组，8 层）
//! ```
//!
//! 注释是另起一行的 `;` 注释：回编时整行跳过，所以加不加注释编回去都逐字节相同。不认命令的意思（哪个参数是图、哪个是声音），
//! 只看名字在游戏的资源里有没有：一个名字在几个类别里都有时全部列出。不是资源的名字不注。

use std::collections::{BTreeMap, BTreeSet};

/// 注释行的开头（缩进之后）。
pub const MARK: &str = ";! @resource ";
/// 旧版工具生成的资源注释前缀（重新标注时一并剥离，保持向后兼容）。
const LEGACY_MARK: &str = "; @resource ";

/// 一个游戏的资源目录：名字（小写、不带扩展名）→ 出处说明。
#[derive(Debug, Default, Clone)]
pub struct Catalog {
    files: BTreeMap<String, BTreeSet<String>>,
    /// 分槽图层组（`ha01_1.hg3`、`ha01_02.hg3`……）：前缀 → (出处说明, 层数)。
    groups: BTreeMap<String, (String, usize)>,
}

impl Catalog {
    /// `entries`：(虚拟路径 `image:bg01a_111.hg3`, 实际位置说明)。
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut c = Catalog::default();
        let mut layers: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for (vpath, place) in entries {
            let (cat, name) = vpath.split_once(':').unwrap_or(("", vpath.as_str()));
            let stem = name.rsplit_once('.').map_or(name, |(s, _)| s).to_lowercase();
            let base = stem.rsplit(['\\', '/']).next().unwrap_or(&stem).to_owned();
            c.files.entry(base).or_default().insert(trf!("{vpath}（{place}）", "{vpath} ({place})"));
            if let Some((prefix, _, _)) = crate::stand::layer_name(name.rsplit(['\\', '/']).next().unwrap_or(name)) {
                let e = layers.entry(prefix.to_lowercase()).or_insert_with(|| (format!("{cat}:{prefix}_*"), 0));
                e.1 += 1;
            }
        }
        c.groups = layers;
        c
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// 名字 `token` 是哪些资源（没有就是空的）。
    fn resolve(&self, token: &str) -> Vec<String> {
        let key = token.to_lowercase();
        if let Some(found) = self.files.get(&key) {
            return found.iter().cloned().collect();
        }
        match self.groups.get(&key) {
            Some((spec, n)) => {
                vec![tr!(format!("{spec}（分槽图层组，{n} 层）"), format!("{spec} (slot layer group, {n} {})", vnab_core::log::noun(*n, "layers")))]
            }
            None => Vec::new(),
        }
    }
}

/// 命令文字里可能是名字的段：字母、数字、`_`、`-`、`.`、`\`、`/` 连成的，里面至少有一个 ASCII 字母。
fn tokens(cmd: &str) -> Vec<&str> {
    cmd.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '\\' | '/')))
        .filter(|t| t.len() >= 2 && t.bytes().any(|b| b.is_ascii_alphabetic()))
        .collect()
}

/// 给剧本反汇编文本（[`crate::cst`]）加上资源出处注释：每条 `cmd` 后面另起一行 `; @resource …`。
/// 以前加过的注释先去掉（重新算）。
pub fn annotate_cst(text: &str, catalog: &Catalog) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let trimmed = body.trim_start();
        if trimmed.starts_with(MARK) || trimmed.starts_with(LEGACY_MARK) {
            continue;
        }
        out.push_str(line);
        let Some(cmd) = trimmed.strip_prefix("cmd ") else { continue };
        let mut seen = BTreeSet::new();
        let notes: Vec<String> = tokens(cmd)
            .into_iter()
            .filter(|t| seen.insert(t.to_lowercase()))
            .filter_map(|t| {
                let found = catalog.resolve(t);
                (!found.is_empty()).then(|| format!("{t} → {}", found.join(" | ")))
            })
            .collect();
        if notes.is_empty() {
            continue;
        }
        if !line.ends_with('\n') {
            out.push_str(if text.contains("\r\n") { "\r\n" } else { "\n" });
        }
        let indent = &body[..body.len() - trimmed.len()];
        let newline = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
        out.push_str(&format!("{indent}{MARK}{}{newline}", notes.join("; ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        Catalog::new(
            [
                ("image:bg01a_111.hg3", "散文件 image\\bg01a_111.hg3"),
                ("image:ha01_1.hg3", "image.int"),
                ("image:ha01_02.hg3", "image.int"),
                ("pcm_a:A_HD_06H_001.ogg", "pcm_a.int"),
                ("scene:HD_07.cst", "scene.int"),
                ("bgm:bgm24.ogg", "bgm.int"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned())),
        )
    }

    #[test]
    fn notes_follow_commands_and_are_comments() {
        let text = ".encoding cp932\n\n    cmd bg 0 bg01a_111\n    cmd eg 1 ha01,1,1,3,2\n    cmd pcm A_HD_06H_001\n    cmd wait 60\n    msg bg01a_111\n    cmd next HD_07\n";
        let got = annotate_cst(text, &catalog());
        // 括号随界面语言（全角 / 半角）：只看括号外面的部分。
        assert!(got.contains("    cmd bg 0 bg01a_111\n    ;! @resource bg01a_111 → image:bg01a_111.hg3"), "{got}");
        assert!(got.contains("散文件 image\\bg01a_111.hg3"), "{got}");
        assert!(got.contains(";! @resource ha01 → image:ha01_*"), "{got}");
        assert!(got.contains(";! @resource A_HD_06H_001 → pcm_a:A_HD_06H_001.ogg"), "{got}");
        assert!(got.contains(";! @resource HD_07 → scene:HD_07.cst"), "{got}");
        // 不是资源的、正文里的不注；再注一遍结果不变；旧 `; @resource ` 也能干净替换。
        assert!(!got.contains("@resource wait") && got.matches("@resource").count() == 4);
        assert_eq!(annotate_cst(&got, &catalog()), got);
        assert_eq!(annotate_cst(&got.replace(";! @resource ", "; @resource "), &catalog()), got);
        // 注释行回编时跳过：记录和不加注释时一样。
        assert_eq!(crate::cst::disasm::parse_text(&got).unwrap().0, crate::cst::disasm::parse_text(text).unwrap().0);
    }
}
