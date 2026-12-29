//! Explicit alternatives declared by LV_Sandbox_MainGame. These are viewer
//! presets, not predictions about which Blueprint executes at runtime.
use vnab_core::browse::{EngineSettings, SettingField, SettingKind};
pub const KEY: &str = "level_preview";
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Base,
    Main,
    SearchWin,
    SearchLose,
    Event,
    Opening,
    Cinematic,
}
impl Mode {
    const ALL: [Self; 6] = [Self::Base, Self::Main, Self::SearchWin, Self::SearchLose, Self::Event, Self::Opening];
    pub fn value(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Main => "main",
            Self::SearchWin => "search_win",
            Self::SearchLose => "search_lose",
            Self::Event => "event_000",
            Self::Opening => "opening",
            Self::Cinematic => "cinematic",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Base => tr!("常驻", "Always loaded"),
            Self::Main => tr!("主游戏", "Main game"),
            Self::SearchWin => tr!("搜索成功", "Search win"),
            Self::SearchLose => tr!("搜索失败", "Search lose"),
            Self::Event => tr!("事件 000", "Event 000"),
            Self::Cinematic => tr!("剧情镜头", "Cinematic"),
            Self::Opening => tr!("开场区域", "Opening area"),
        }
    }
    pub fn from_settings(s: &EngineSettings) -> Self {
        s.get(KEY).and_then(|v| v.as_str()).and_then(|key| Self::ALL.into_iter().find(|s| s.value() == key)).unwrap_or_default()
    }
    pub fn selector(self) -> vnab_core::browse::mesh::LayoutSelect {
        vnab_core::browse::mesh::LayoutSelect { setting: KEY.into(), selected: self.value().into(), options: Self::choices() }
    }
    fn choices() -> Vec<(String, String)> {
        Self::ALL.into_iter().map(|s| (s.value().into(), s.label().into())).collect()
    }
    pub fn setting() -> SettingField {
        SettingField {
            key: KEY,
            title: tr!("主关卡布局", "Main level layout").into(),
            note: tr!("仅切换主关卡预览的子关卡，不运行游戏逻辑。", "Changes sublevels in the main level preview, without running game logic.").into(),
            kind: SettingKind::Choice { default: Self::Base.value().into(), options: Self::choices() },
        }
    }
    pub fn load(self, path: &str, always: bool) -> bool {
        let stem = path.rsplit('/').next().unwrap_or("");
        let suffix = stem.strip_prefix("LV_Sandbox_").and_then(|s| s.strip_suffix(".umap"));
        if always && self != Self::Opening {
            return true;
        }
        match self {
            Self::Base => false,
            Self::Cinematic => suffix == Some("MainGame_Light_Search_Backup"),
            Self::Main => matches!(suffix, Some("MainGame_Light_MainGame" | "MainGame_Fog_MainGame")),
            Self::SearchWin => matches!(suffix, Some("MainGame_Light_Search" | "MainGame_Fog_Seach_Win" | "SearchMode_Fam")),
            Self::SearchLose => matches!(suffix, Some("MainGame_Light_Search" | "MainGame_Fog_Seach_Lose" | "SearchMode_Fam")),
            Self::Event => matches!(suffix, Some("MainGame_Light_Event000" | "MainGame_Fog_Event000")),
            Self::Opening => matches!(suffix, Some("Opening_Env" | "Opening_Prop" | "Opening_Light")),
        }
    }
}
