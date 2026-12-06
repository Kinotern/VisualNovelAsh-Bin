//! 立绘查看器偏好设置，持久化至 `%APPDATA%\vnab\viewer.toml`。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const GROUPS_W: (f32, f32, f32) = (150., 420., 230.);
pub const THUMBS_W: (f32, f32, f32) = (190., 900., 356.);
pub const INFO_W: (f32, f32, f32) = (200., 460., 260.);
/// 右栏属性区的高度：最小、最大、默认。
pub const PROPS_H: (f32, f32, f32) = (60., 600., 180.);

/// 背景键约定：`checker`、`solid`、`game:<图库背景键>`、`custom:<图像文件路径>`。
pub const BG_CHECKER: &str = "checker";
pub const BG_SOLID: &str = "solid";
pub const BG_GAME: &str = "game:";
pub const BG_CUSTOM: &str = "custom:";
/// 变体单层背景键（Tab 分隔条目、变体、层索引与层名），用于“设为背景”，仅渲染该层自身图像。
pub const BG_LAYER: &str = "layer:";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerSettings {
    /// 当前预览背景键（见 `BG_*` 常量）。
    pub background: String,
    /// 纯色背景值（`#rrggbb`）。
    pub solid: String,
    /// 已导入的自定义背景图像路径列表。
    pub custom_files: Vec<String>,
    /// 已导入的自定义背景目录列表（打开时递归扫描子目录）。
    pub custom_dirs: Vec<String>,
    /// 导出时合成当前背景（开启时不执行裁边）。
    pub with_background: bool,
    /// 在预览和导出时裁掉透明边缘。
    pub trim: bool,
    pub playing: bool,
    /// 隐藏无法合成的图（缺素材、合成失败、只有占位层这些没有像素可显示的组和图），默认开；关着时照样列出、写明原因。
    pub hide_broken: bool,
    /// 每页（`sprite` / `cg` / `other`）的分组栏、图列表收起着没有。
    pub folded_panels: BTreeMap<String, [bool; 2]>,
    /// 每页右侧信息 / 图层面板是否折叠。
    pub info_folded: BTreeMap<String, bool>,
    /// 查看器内 Live2D 右侧分析面板是否展开。
    pub live2d_panel: bool,
    /// 查看器内 Live2D 右侧分析面板宽度。
    pub live2d_panel_w: f32,
    /// 动画 / 视频预览循环开关（默认开启，便于短动画与循环 CG 鉴赏）。
    pub anim_loop: bool,
    /// 右栏属性区的高度（下面是图层面板）。
    pub props_h: f32,
    /// 属性区收起着（只留信息行）。
    pub props_folded: bool,
    /// 图层面板的宽度（分层图时在舞台右边）。
    pub layers_w: f32,
    /// 分层图画布上显示选中图层的虚线边框。
    pub layer_frame: bool,
    /// 维度选项记忆（维度键 → 选定值），在所有提供该维度的条目间共享。
    pub facets: BTreeMap<String, String>,
    /// 分组列表中处于折叠状态的分类名集合。
    pub collapsed: BTreeSet<String>,
    /// 按窗口标题与页签记忆的上次选中条目（`<标题>\u{1}<页签>`）。
    pub last_item: BTreeMap<String, String>,
    /// 按窗口标题记忆的上次打开页签（`sprite` / `cg` / `other`）。
    pub last_page: BTreeMap<String, String>,
    /// 各页签独立的面板宽度 `[分组栏, 缩略图栏, 信息栏]`（唯一持久化来源）；下方三项仅为当前页运行时工作宽度。
    pub page_widths: BTreeMap<String, [f32; 3]>,
    #[serde(skip)]
    pub groups_w: f32,
    #[serde(skip)]
    pub thumbs_w: f32,
    #[serde(skip)]
    pub info_w: f32,
}

impl Default for ViewerSettings {
    fn default() -> Self {
        Self {
            background: BG_CHECKER.into(),
            solid: "#282830".into(),
            custom_files: Vec::new(),
            custom_dirs: Vec::new(),
            with_background: false,
            trim: false,
            playing: true,
            hide_broken: true,
            folded_panels: BTreeMap::new(),
            info_folded: BTreeMap::new(),
            live2d_panel: true,
            live2d_panel_w: crate::preview::live2d::PANEL_W.2,
            anim_loop: true,
            props_h: PROPS_H.2,
            props_folded: true,
            layers_w: crate::preview::layers::PANEL_W.2,
            layer_frame: true,
            facets: BTreeMap::new(),
            collapsed: BTreeSet::new(),
            last_item: BTreeMap::new(),
            last_page: BTreeMap::new(),
            page_widths: BTreeMap::new(),
            groups_w: GROUPS_W.2,
            thumbs_w: THUMBS_W.2,
            info_w: INFO_W.2,
        }
    }
}

impl ViewerSettings {
    pub fn path() -> anyhow::Result<PathBuf> {
        vnab_core::fsx::settings_file("viewer.toml")
    }

    /// 解析设置文本（语法无效时显式报错），并将各数值钳制到合法范围。
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut s: Self = toml::from_str(text)?;
        s.groups_w = GROUPS_W.2;
        s.thumbs_w = THUMBS_W.2;
        s.info_w = INFO_W.2;
        s.normalize();
        Ok(s)
    }

    /// 读取 `viewer.toml`（文件不存在时返回默认值）；解析失败时先重命名备份为 `.toml.bad` 再返回错误。
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(anyhow::Error::new(e).context(path.display().to_string())),
        };
        Self::parse(&text).map_err(|e| {
            let bad = path.with_extension("toml.bad");
            let kept = std::fs::rename(path, &bad).map_or_else(
                |r| trf!("改名备份也失败了：{r}", "renaming it for backup failed too: {r}"),
                |()| trf!("原文件已重命名为 {}，当前使用默认设置", "The file was renamed to {}; default settings are in use", bad.display()),
            );
            e.context(trf!("查看器设置文件 {} 已损坏（{kept}）", "Viewer settings file {} is broken ({kept})", path.display()))
        })
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, format!("# {}\n{text}", tr!("立绘查看器的界面设置（自动保存）", "Character viewer settings (saved automatically)")))?;
        Ok(())
    }

    pub fn normalize(&mut self) {
        let clamp = |v: f32, (lo, hi, def): (f32, f32, f32)| if v.is_finite() { v.clamp(lo, hi) } else { def };
        self.groups_w = clamp(self.groups_w, GROUPS_W);
        self.thumbs_w = clamp(self.thumbs_w, THUMBS_W);
        self.info_w = clamp(self.info_w, INFO_W);
        self.props_h = clamp(self.props_h, PROPS_H);
        let lw = crate::preview::layers::PANEL_W;
        self.layers_w = clamp(self.layers_w, lw);
        for w in self.page_widths.values_mut() {
            *w = [clamp(w[0], GROUPS_W), clamp(w[1], THUMBS_W), clamp(w[2], INFO_W)];
        }
        if super::logic::parse_color(&self.solid).is_none() {
            self.solid = Self::default().solid;
        }
        let known = [BG_CHECKER, BG_SOLID].contains(&self.background.as_str())
            || self.background.starts_with(BG_GAME)
            || self.background.starts_with(BG_CUSTOM)
            || self.background.starts_with(BG_LAYER);
        if !known {
            self.background = BG_CHECKER.into();
        }
    }

    #[must_use]
    pub fn solid_rgb(&self) -> [u8; 3] {
        super::logic::parse_color(&self.solid).unwrap_or([0x28, 0x28, 0x30])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut s = ViewerSettings { background: "custom:D:\\bg\\a.png".into(), trim: true, hide_broken: false, ..Default::default() };
        s.page_widths.insert("sprite".into(), [260., 360., 300.]);
        s.folded_panels.insert("cg".into(), [true, false]);
        s.facets.insert("size".into(), "L".into());
        s.collapsed.insert("人物".into());
        s.custom_dirs.push("D:\\背景".into());
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(!text.contains("groups_w") && !text.contains("thumbs_w") && !text.contains("info_w"));
        assert_eq!(ViewerSettings::parse(&text).unwrap(), s);
    }

    #[test]
    fn save_and_load_file() {
        let dir = std::env::temp_dir().join(format!("vnab-viewer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("viewer.toml");
        let s = ViewerSettings { with_background: true, solid: "#102030".into(), ..Default::default() };
        s.save(&path).unwrap();
        assert_eq!(ViewerSettings::load(&path).unwrap(), s);

        // 损坏的 TOML 必须报错并自动改名为 .toml.bad 备份。
        std::fs::write(&path, "not toml [").unwrap();
        assert!(ViewerSettings::load(&path).is_err());
        assert!(path.with_extension("toml.bad").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_values_are_repaired() {
        let s = ViewerSettings::parse("props_h = 5000.0\nsolid = \"nope\"\nbackground = \"weird\"\n[page_widths]\nsprite = [10.0, 5.0, 9999.0]\n").unwrap();
        assert!((s.props_h - PROPS_H.1).abs() < 1e-6 && ViewerSettings::default().hide_broken);
        assert_eq!(s.page_widths.get("sprite").copied(), Some([GROUPS_W.0, THUMBS_W.0, INFO_W.1]));
        assert_eq!(s.solid, ViewerSettings::default().solid);
        assert_eq!(s.background, BG_CHECKER);
        assert!(ViewerSettings::parse("not toml [").is_err());
        // `layer:` 背景设置允许持久化，不被重置为棋盘格。
        let layer_bg = format!("{BG_LAYER}item\tvar\t0\tbase");
        let parsed = ViewerSettings::parse(&format!("background = {:?}\n", layer_bg)).unwrap();
        assert_eq!(parsed.background, layer_bg);
    }
}
