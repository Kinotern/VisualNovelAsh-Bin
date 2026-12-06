//! `pic gallery`：列出图库（和立绘查看器同一份），`--render` 时全部写成 PNG，按查看器三页分到
//! `gallery\{sprite,cg,other}`（[`vnab_core::workplace::gallery`]）。

use std::path::Path;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::{Gallery, Shelf};
use vnab_core::log::{Cat, Group, Line, Table, count, noun};
use vnab_core::{tr, trf, workplace};

fn pics(n: usize) -> String {
    if vnab_core::i18n::zh() { format!("{} 张图", count(n)) } else { format!("{} {}", count(n), noun(n, "pictures")) }
}

fn groups_qty(n: usize) -> String {
    if vnab_core::i18n::zh() { format!("{} 组", count(n)) } else { format!("{} {}", count(n), noun(n, "groups")) }
}

fn items_qty(n: usize) -> String {
    if vnab_core::i18n::zh() { format!("{} 项", count(n)) } else { format!("{} {}", count(n), noun(n, "items")) }
}

/// `work`：工作目录。`stills`：一项里静止的图有几张（排在前面）；动作的画面太多，批量只写静止的。`bases`：输出路径相对谁写
/// （工作目录、游戏目录）。
pub fn run(v: &dyn Gallery, work: &Path, bases: &[&Path], render: bool, stills: impl Fn(&str) -> usize, task: &Task) -> Result<()> {
    let index = v.index();
    let mut all: Vec<(Shelf, String, String)> = Vec::new();
    for g in &index {
        let (group, it_list, shelf) = (&g.name, &g.items, &g.shelf);
        let mut table = Table::new(&[tr!("项", "Item"), tr!("张数>", "Count>"), tr!("示例", "Samples")]);
        for it in it_list {
            let (key, label) = (&it.key, &it.label);
            task.check()?;
            let variants = v.variants(key);
            let sample = if variants.len() <= 3 {
                variants.iter().map(|x| x.1.as_str()).collect::<Vec<_>>().join(" · ")
            } else {
                let first: Vec<&str> = variants.iter().take(2).map(|x| x.1.as_str()).collect();
                format!("{} · …", first.join(" · "))
            };
            table.row([label.clone(), count(variants.len()), vnab_core::text::truncate(&sample, 48)]);
            let n = stills(key);
            all.extend(variants.into_iter().take(n).map(|x| (*shelf, key.clone(), x.0)));
        }
        let head = Line::info(Cat::List, format!("{} · {group}", shelf.title())).value(items_qty(it_list.len()));
        task.put(Group::new(head).open().with(table));
    }
    if !render {
        task.total(Line::ok(Cat::List, trf!("{} · {}", "{} · {}", groups_qty(index.len()), pics(all.len()))));
        return Ok(());
    }
    let mut n = 0;
    for shelf in Shelf::ALL {
        let shelf_items: Vec<(String, String)> = all.iter().filter(|x| x.0 == shelf).map(|x| (x.1.clone(), x.2.clone())).collect();
        if shelf_items.is_empty() {
            continue;
        }
        let out = workplace::gallery(shelf).under(work);
        let done = v.export(&shelf_items, &out, task)?;
        task.put(Line::ok(Cat::Export, shelf.title()).to(&out, bases).value(pics(done)));
        n += done;
    }
    task.total(Line::ok(Cat::Export, pics(n)).to(&workplace::GALLERY.under(work), bases));
    task.summary()
}

/// 查看器分组栏里一类的名字：页签已经写着页名（立绘、CG），类名和页名一样时不再重复（“立绘 · 萌美奈”写成“萌美奈”）；
/// 别的类（背景、CG 鉴赏……）照写类名。
#[must_use]
pub fn group_name(kind: &str, title: &str, shelf: Shelf) -> String {
    match (kind == shelf.title(), title.is_empty()) {
        (_, true) => kind.to_owned(),
        (true, false) => title.to_owned(),
        (false, false) => format!("{kind} · {title}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_name_is_not_repeated() {
        let sprite = Shelf::Sprite.title();
        assert_eq!(group_name(sprite, "萌美奈", Shelf::Sprite), "萌美奈");
        assert_eq!(group_name(sprite, "", Shelf::Sprite), sprite);
        assert_eq!(group_name("CG", "ev", Shelf::Cg), "ev");
        assert_eq!(group_name("背景", "bg", Shelf::Other), "背景 · bg");
    }
}
