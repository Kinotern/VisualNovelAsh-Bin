//! 一组图层：PIMG（图在同一个 PSB 里），或者图层表（数据包 `.pbd`、PSD 导出的 `.txt`；各层的图是单独的文件 `<表名>_<图层编号>`）。
//! 读法照游戏的 `psdlayer.tjs`（`loadPBD`、`loadTXT`、`loadDATA`），画法见 [`crate::pimg`]。

use std::sync::Arc;

use anyhow::{Context, Result};

use crate::compose::{COPY, Cache, Part, Place, Plan, find_image};
use crate::datapack::{Pack, is_datapack};
use crate::game::{Game, ext_of};
use crate::images;
use crate::ops::{self, Kind};
use crate::pimg::{self, Pimg};
use crate::psb::{Psb, Value};
use crate::text;

/// `.txt` 图层表的第一行（PSD 导出时写的列名，是注释）。
const TABLE_HEAD: &str = "#layer_type\t";

/// `.txt` 图层表的列，次序是引擎写死的（`PSDInfo.infonames`）；第一行的列名只是注释，引擎不看。
const COLUMNS: [&str; 14] =
    ["layer_type", "name", "left", "top", "width", "height", "type", "opacity", "visible", "layer_id", "group_layer_id", "base", "images", "diff_id"];

/// 图在哪。
enum Images {
    Psb(Arc<Psb>, (usize, usize)),
    Files,
}

pub struct Sheet {
    pub pimg: Pimg,
    images: Images,
}

fn leaf(name: &str) -> &str {
    let l = name.rsplit(['/', '>']).next().unwrap_or(name);
    l.rsplit_once('.').map_or(l, |x| x.0)
}

/// 图层表的各行（`internalLoadTXT`）：`#` 开头的行作为注释跳过（但记录首行表头名）；
/// 0..14 列按 [`COLUMNS`] 的固定次序映射，超出 14 列的非空附加列不丢弃，写入字典流向 [`pimg::Layer::extra`]。
fn rows(t: &str) -> Vec<Value> {
    let header_cols: Vec<&str> =
        t.lines().find_map(|l| l.trim_start_matches('\u{FEFF}').strip_prefix('#')).map(|h| h.split('\t').map(str::trim).collect()).unwrap_or_default();
    let row = |l: &str| {
        let mut dict: Vec<(String, Value)> = Vec::new();
        for (idx, val) in l.split('\t').enumerate() {
            if val.is_empty() {
                continue;
            }
            let key = if let Some(&fixed) = COLUMNS.get(idx) {
                fixed.to_owned()
            } else {
                let hdr = header_cols.get(idx).copied().unwrap_or_default();
                if !hdr.is_empty() && !pimg::LAYER_KEYS.contains(&hdr) { hdr.to_owned() } else { format!("col_{idx}") }
            };
            dict.push((key, Value::str(val)));
        }
        Value::Dict(dict)
    };
    t.lines().filter(|l| !l.trim_start_matches('\u{FEFF}').starts_with('#') && !l.is_empty()).map(row).collect()
}

/// 解码后的 `.txt` 文本是否以 PSD 图层表表头开头。
pub fn is_text_table(text: &str) -> bool {
    text.trim_start_matches('\u{FEFF}').starts_with(TABLE_HEAD)
}

fn starts_with_utf16le_ascii(bytes: &[u8], ascii: &str) -> bool {
    let need = ascii.len() * 2;
    let Some(prefix) = bytes.get(..need) else { return false };
    prefix.as_chunks::<2>().0.iter().zip(ascii.as_bytes()).all(|(&pair, &ch)| pair == [ch, 0])
}

/// 用开头 64 字节快速预筛 `.txt` 是否有可能是 PSD 图层表，避免对普通 `.txt` 整文件读盘解码。
fn txt_head_may_be_table(head: &[u8], encoding: Option<vnab_core::encoding::Codepage>) -> bool {
    if head.starts_with(&[0xFE, 0xFE]) {
        return true;
    }
    if head.starts_with(&[0xFF, 0xFE]) || encoding == Some(vnab_core::encoding::Codepage::Utf16Le) {
        let mut rest = head;
        while let Some(next) = rest.strip_prefix(&[0xFF, 0xFE]) {
            rest = next;
        }
        return starts_with_utf16le_ascii(rest, TABLE_HEAD);
    }
    if encoding == Some(vnab_core::encoding::Codepage::Utf16Be) {
        return true;
    }
    let mut rest = head;
    while let Some(next) = rest.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        rest = next;
    }
    rest.starts_with(TABLE_HEAD.as_bytes())
}

/// 是不是图层表：`.pbd` 是数据包；`.txt` 解码后第一行是 PSD 导出写的列名。
/// 只供浏览、分组用（引擎只在立绘定义、脚本指名时才当图层表读，不看内容）。
pub fn is_table(game: &Game, a: usize, i: usize) -> Result<bool> {
    let arc = game.archive(a)?;
    let e = arc.entry(i)?;
    Ok(match ext_of(&e.name).as_str() {
        "pbd" => {
            if !is_datapack(&arc.head(i, 64)?) {
                return Ok(false);
            }
            open_from_datapack(&e.name, &arc.read(i)?)?.is_some()
        }
        "txt" => {
            let head = arc.head(i, 64)?;
            if ops::detect_member(&e.name, &head) != Kind::Text || !txt_head_may_be_table(&head, game.encoding) {
                return Ok(false);
            }
            let b = arc.read(i)?;
            is_text_table(&text::decode(&b, game.encoding)?.text)
        }
        _ => false,
    })
}

/// Probe a table once and retain its structure for CG variant indexing.
pub(crate) fn probe_table(game: &Game, a: usize, i: usize) -> Result<Option<Pimg>> {
    let arc = game.archive(a)?;
    let e = arc.entry(i)?;
    match ext_of(&e.name).as_str() {
        "pbd" => {
            if !is_datapack(&arc.head(i, 64)?) {
                return Ok(None);
            }
            let found = open_from_datapack(&e.name, &arc.read(i)?)?;
            Ok(found.map(|s| s.pimg))
        }
        "txt" => {
            let head = arc.head(i, 64)?;
            if ops::detect_member(&e.name, &head) != Kind::Text || !txt_head_may_be_table(&head, game.encoding) {
                return Ok(None);
            }
            let t = text::decode(&arc.read(i)?, game.encoding)?.text;
            if !is_text_table(&t) {
                return Ok(None);
            }
            let found = open_from_text(&e.name, &t)?;
            Ok(found.map(|s| s.pimg))
        }
        _ => Ok(None),
    }
}

/// 从已解码的 `.txt` 图层表文本直接构造 [`Sheet`]（避免重复读取与解码）。
pub fn open_from_text(name: &str, text: &str) -> Result<Option<Sheet>> {
    if !is_text_table(text) {
        return Ok(None);
    }
    let list = rows(text);
    Ok(Pimg::from_table(&list, leaf(name)).with_context(|| name.to_owned())?.map(|pimg| Sheet { pimg, images: Images::Files }))
}

/// 从已读取的 `.pbd` 数据包字节直接构造 [`Sheet`]（避免重复读取）。
pub fn open_from_datapack(name: &str, bytes: &[u8]) -> Result<Option<Sheet>> {
    let list = match Pack::parse(bytes, b"")?.value {
        Value::List(l) => l,
        _ => return Ok(None),
    };
    Ok(Pimg::from_table(&list, leaf(name)).with_context(|| name.to_owned())?.map(|pimg| Sheet { pimg, images: Images::Files }))
}

/// 图层表里写了哪些图（图片成员的名字，不带扩展名）。
pub fn table_images(game: &Game, a: usize, i: usize) -> Result<Vec<String>> {
    let cache = Cache::default();
    let found = open(game, &cache, a, i)?;
    Ok(found.map(|s| s.pimg.layers.into_iter().filter_map(|l| l.resource).collect()).unwrap_or_default())
}

/// Index-only PSB structure; no empty resource payload escapes into render/edit
/// caches. Unsupported layouts and failed fast probes use the full parser.
pub(crate) fn psb_metadata(game: &Game, a: usize, i: usize) -> Result<Option<Psb>> {
    let arc = game.archive(a)?;
    let head = game.picture_head(a, i, 64)?;
    let total = game.picture_tag(a, i).1.map_or(arc.entry(i)?.size, |(_, size)| size);
    let Some(end) = Psb::metadata_len(&head, total) else { return Ok(None) };
    let prefix = if end <= head.len() { head[..end].to_vec() } else { game.picture_head(a, i, end)? };
    Ok(Psb::parse_metadata(&prefix, total, game.psb_key).ok())
}

pub(crate) fn pimg_metadata(game: &Game, cache: &Cache, a: usize, i: usize) -> Result<Option<Pimg>> {
    if let Some(metadata) = psb_metadata(game, a, i)? {
        return if pimg::is_pimg(&metadata) { Pimg::parse(&metadata).map(Some) } else { Ok(None) };
    }
    Ok(open(game, cache, a, i)?.map(|s| s.pimg))
}

/// 一个成员里的图层；不是的给 None。
pub fn open(game: &Game, cache: &Cache, a: usize, i: usize) -> Result<Option<Sheet>> {
    let arc = game.archive(a)?;
    let name = &arc.entry(i)?.name;
    match ops::detect_member(name, &arc.head(i, 64)?) {
        Kind::Psb => {
            let psb = cache.psb(game, a, i)?;
            if !pimg::is_pimg(&psb) {
                return Ok(None);
            }
            Ok(Some(Sheet { pimg: Pimg::parse(&psb).with_context(|| name.clone())?, images: Images::Psb(psb, (a, i)) }))
        }
        Kind::DataPack => open_from_datapack(name, &arc.read(i)?),
        Kind::Text if ext_of(name) == "txt" => {
            let t = text::decode(&arc.read(i)?, game.encoding)?.text;
            open_from_text(name, &t)
        }
        _ => Ok(None),
    }
}

impl Sheet {
    /// 按选的图层拼：从下往上，最下面一张原样拷贝；层的大小是图的大小。
    pub fn plan(&self, game: &Game, shown: &[bool]) -> Result<Plan> {
        let mut parts = Vec::new();
        for (n, i) in self.pimg.painted(shown).into_iter().enumerate() {
            let l = &self.pimg.layers[i];
            let key = l.resource.clone().with_context(|| l.name.clone())?;
            let (place, size) = match &self.images {
                Images::Psb(psb, at) => {
                    let b = self.pimg.bytes(psb, i).with_context(|| trf!("找不到图层的图 {key}", "layer image {key} not found"))?;
                    (Place::Resource(at.0, at.1, key.clone()), images::size(b).with_context(|| trf!("{key} 不是支持的图片格式", "{key} is not a known image"))?)
                }
                Images::Files => {
                    let (a, i) = find_image(game, &key)?.with_context(|| trf!("找不到图层的图 {key}", "layer image {key} not found"))?;
                    let size = images::size(&game.picture_head(a, i, 4096)?).with_context(|| trf!("{key} 不是支持的图片格式", "{key} is not a known image"))?;
                    (Place::Member(a, i), size)
                }
            };
            let blend = if n == 0 && l.opacity == 255 { COPY } else { l.blend };
            parts.push(Part { name: l.name.clone(), left: l.left, top: l.top, size, opacity: l.opacity, blend, place });
        }
        Ok(Plan { width: self.pimg.width, height: self.pimg.height, parts })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dracu_ui_datapack_is_not_gallery_image() {
        use vnab_core::engine::Gallery as _;
        let (Some(ui), Some(layer)) = (std::env::var_os("VNAB_DRACU_UI_PBD"), std::env::var_os("VNAB_DRACU_LAYER_PBD")) else { return };
        let ui = std::fs::read(ui).unwrap();
        let layer = std::fs::read(layer).unwrap();
        assert!(is_datapack(&ui) && is_datapack(&layer));
        assert!(open_from_datapack("afterstory_cn.pbd", &ui).unwrap().is_none());
        assert!(open_from_datapack("hero.pbd", &layer).unwrap().is_some());
        assert!(!crate::viewer::is_image("uipsd/afterstory_cn.pbd"));

        let dir = crate::samples::TempDir::new("pbd-gallery-kind");
        crate::xp3::tests::create(
            &[("uipsd/afterstory_cn.pbd", &ui, false), ("fgimage/hero.pbd", &layer, false)],
            &crate::keys::Scheme::Plain,
            &dir.0.join("data.xp3"),
        );
        let game = Arc::new(Game::open(Some(dir.0.clone()), Some(dir.0.join("work"))).unwrap());
        let ui_at = game.find("uipsd/afterstory_cn.pbd").unwrap();
        let layer_at = game.find("fgimage/hero.pbd").unwrap();
        assert!(!is_table(&game, ui_at.0, ui_at.1).unwrap());
        assert!(probe_table(&game, ui_at.0, ui_at.1).unwrap().is_none());
        assert!(is_table(&game, layer_at.0, layer_at.1).unwrap());
        assert!(probe_table(&game, layer_at.0, layer_at.1).unwrap().is_some());
        let index = crate::viewer::Viewer::new(&game).unwrap().index();
        let labels: Vec<&str> = index.iter().flat_map(|g| g.items.iter().map(|i| i.label.as_str())).collect();
        assert!(!labels.iter().any(|s| s.contains("afterstory")));
        assert!(labels.iter().any(|s| s.contains("hero")));
    }

    #[test]
    fn text_tables() {
        // 列按引擎的次序，第一行的列名不看；空格子不写。
        let t = "\u{FEFF}#whatever\n\t\t\t\t8\t4\n0\t体\t1\t2\t3\t4\t13\t255\t1\t5\t7\n2\t組\t\t\t\t\t\t\t1\t7\n0\t名\t0\t0\t1\t1\t13\t255\t0\t0\n";
        let p = Pimg::from_table(&rows(t), "ch").unwrap().unwrap();
        assert_eq!((p.width, p.height, p.layers.len()), (8, 4, 3));
        assert_eq!((p.layers[0].resource.as_deref(), p.parent(0), p.layers[1].is_group()), (Some("ch_5"), Some(1), true));
        assert_eq!(p.layers[2].resource.as_deref(), Some("0"));
        assert!(Pimg::from_table(&[], "x").unwrap().is_none());
        // 没有画布大小的一行、组找不到的报错。
        assert!(Pimg::from_table(&rows("0\t体\t1\t2\t3\t4\t13\t255\t1\t5\n"), "ch").is_err());
        assert!(Pimg::from_table(&rows("\t\t\t\t8\t4\n0\t体\t1\t2\t3\t4\t13\t255\t1\t5\t9\n"), "ch").is_err());

        // 超出第 14 列的附加列不丢弃，进入 Layer::extra。
        let ext_t = "#layer_type\tname\tleft\ttop\twidth\theight\ttype\topacity\tvisible\tlayer_id\tgroup_layer_id\tbase\timages\tdiff_id\tcustom_tag\textra_note\n\
            \t\t\t\t10\t10\n\
            0\t顔\t1\t2\t3\t4\t13\t255\t1\t5\t\t\t\t\tblush_on\tkeep_me\tfallback_val\n";
        let ep = Pimg::from_table(&rows(ext_t), "ch").unwrap().unwrap();
        assert_eq!(ep.layers.len(), 1);
        assert_eq!(
            ep.layers[0].extra,
            vec![
                ("custom_tag".to_owned(), Value::str("blush_on")),
                ("extra_note".to_owned(), Value::str("keep_me")),
                ("col_16".to_owned(), Value::str("fallback_val")),
            ]
        );
    }
}
