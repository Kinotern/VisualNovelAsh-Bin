//! 封包成员的种类：按引擎怎么用它定，不看内容。
//!
//! 引擎只按 `EAGLS.INI` 的三个路径打开封包（[`crate::ini::Category`]）：脚本封包里的成员都是脚本（`41` / `42` / `80`
//! 按名字装载，逆向笔记 C5：没有文件头，散文件和成员格式一样）；图片封包里引擎找 `名.bmp`（原始 BMP）和 `名.gr`
//! （§1.2 B1）；声音封包里找 `名.wav`、`名.ogg`（F6）。别的封包、别的扩展名引擎不会当这些东西读，这里是 [`Class::Other`]。

use crate::game::ext_of;
use crate::ini::Category;

/// 成员的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Other,
    Script,
    Gr,
    RawBmp,
    Png,
    Wav,
    Ogg,
}

impl Class {
    /// 封包是 `category` 类（不是引擎的三类之一时 `None`）里叫 `name` 的成员。
    pub fn of(category: Option<Category>, name: &str) -> Self {
        match (category, ext_of(name).as_str()) {
            (Some(Category::Script), _) => Class::Script,
            (Some(Category::Cg), "gr") => Class::Gr,
            (Some(Category::Cg), "bmp") => Class::RawBmp,
            (Some(Category::Cg), "png") => Class::Png,
            (Some(Category::Wave), "wav") => Class::Wav,
            (Some(Category::Wave), "ogg") => Class::Ogg,
            _ => Class::Other,
        }
    }

    pub fn is_image(self) -> bool {
        matches!(self, Class::Gr | Class::RawBmp | Class::Png)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_category_and_name() {
        assert_eq!(Class::of(Some(Category::Script), "x.bin"), Class::Script);
        assert_eq!(Class::of(Some(Category::Cg), "a.GR"), Class::Gr);
        assert_eq!(Class::of(Some(Category::Cg), "a.bmp"), Class::RawBmp);
        assert_eq!(Class::of(Some(Category::Cg), "a.png"), Class::Png);
        assert!(Class::Png.is_image());
        assert_eq!(Class::of(Some(Category::Cg), "a.dat"), Class::Other);
        assert_eq!(Class::of(Some(Category::Wave), "a.ogg"), Class::Ogg);
        assert_eq!(Class::of(None, "a.gr"), Class::Other);
    }
}
