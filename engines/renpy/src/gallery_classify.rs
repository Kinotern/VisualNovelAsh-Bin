//! Image purpose is independent of whether a script references the file.
use vnab_core::engine::Shelf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Sprite,
    Cg,
    Other,
    Background,
    Ui,
    Component,
    Document,
    CgSource,
}
impl Role {
    pub fn shelf(self) -> Shelf {
        match self {
            Self::Sprite => Shelf::Sprite,
            Self::Cg => Shelf::Cg,
            _ => Shelf::Other,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Sprite => tr!("立绘", "Sprite"),
            Self::Cg => "CG",
            Self::Other => tr!("其他素材", "Other assets"),
            Self::Background => tr!("背景", "Background"),
            Self::Ui => tr!("界面素材", "Interface"),
            Self::Component => tr!("立绘组件", "Sprite components"),
            Self::Document => tr!("剧情文档", "Story documents"),
            Self::CgSource => tr!("CG 原始素材", "CG source assets"),
        }
    }
    pub fn group(self, dir: &str) -> String {
        if dir.is_empty() {
            return self.title().into();
        }
        if self == Self::Other { dir.into() } else { format!("{} · {dir}", self.title()) }
    }
}
fn folder(name: &str, candidates: &[&str]) -> bool {
    let name = name.replace('\\', "/").to_ascii_lowercase();
    let Some((dir, _)) = name.rsplit_once('/') else {
        return false;
    };
    dir.split('/').any(|s| candidates.contains(&s))
}
pub fn cg_folder(name: &str) -> bool {
    folder(name, &["cg", "cgs", "eventcg"])
}
pub fn background_folder(name: &str) -> bool {
    folder(name, &["bg", "background", "backgrounds"])
}
pub fn background_name(name: &str) -> bool {
    name.split_whitespace().next().is_some_and(|s| s.eq_ignore_ascii_case("bg") || s.eq_ignore_ascii_case("background"))
}
pub fn classify(name: &str, background_alias: bool, component: bool, referenced: bool, explicit_cg_catalog: bool) -> Role {
    let low = name.replace('\\', "/").to_ascii_lowercase();
    if low.ends_with(".chr") {
        return Role::Other;
    }
    if low.starts_with("gui/") || low.starts_with("images/ui/") {
        return Role::Ui;
    }
    // CG backgrounds are components of the event artwork, including *_bg.png.
    if cg_folder(&low) {
        return Role::Cg;
    }
    if background_alias || background_folder(&low) {
        return Role::Background;
    }
    if folder(&low, &["ui", "menu"]) {
        return Role::Ui;
    }
    if folder(&low, &["poem_special"]) {
        return Role::Document;
    }
    if component {
        return Role::Component;
    }
    if low.starts_with("sprites/") || low.starts_with("characters/") {
        return Role::Sprite;
    }
    // Games such as FreshWomen have no dedicated CG catalog; keep their
    // script image references as scene illustrations. A dedicated catalog
    // takes precedence and prevents unrelated referenced files leaking in.
    if referenced && !explicit_cg_catalog { Role::Cg } else { Role::Other }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backgrounds_and_cg_components_stay_separate() {
        assert_eq!(classify("images/bg/club.png", false, false, true, true), Role::Background);
        assert_eq!(classify("images/cg/n_cg1_bg.png", true, false, false, true), Role::Cg);
        assert_eq!(classify("images/cg/credits/poem.png", false, false, false, true), Role::Cg);
        assert_eq!(classify("images/bg/unused.png", false, false, false, true), Role::Background);
        assert_eq!(classify("images/menu/main_menu.png", false, false, true, true), Role::Ui);
        assert_eq!(classify("images/poem_special/poem.png", false, false, true, true), Role::Document);
        assert_eq!(classify("images/natsuki/1l.png", false, true, true, true), Role::Component);
    }
    #[test]
    fn unknown_reference_is_not_a_cg_catalog_entry() {
        assert_eq!(classify("images/logo.png", false, false, true, true), Role::Other);
        assert_eq!(classify("images/ep9/scene_001.jpg", false, false, true, false), Role::Cg);
        assert_eq!(classify("places/kitchen.png", true, false, true, false), Role::Background);
        assert_eq!(classify("characters/monika.chr", true, true, true, true), Role::Other);
        assert!(background_name("bg club_day"));
        assert!(!background_name("n_cg1_bg"));
    }
}
