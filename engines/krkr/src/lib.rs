//! vnab 的 KiriKiri（吉里吉里 2 / Z）引擎插件：XP3 封包和它的各种过滤器、脚本、文本、图片的解析、导出与回封。

#[macro_use]
extern crate vnab_core;

// 测试里的解码器（插件里由宿主提供，见 `vnab_core::media`）。
#[cfg(test)]
extern crate vnab_media;

pub use vnab_core::{fsx, i18n};

pub mod amv;
pub mod asd;
pub mod autopath;
pub mod browse;
pub mod cmd;
pub mod compose;
pub mod cxdec;
pub mod datapack;
pub mod embedded;
pub mod emote;
pub mod engine;
pub mod game;
pub mod hxv4;
pub mod images;
pub mod io;
pub mod ir;
mod kag;
pub mod keys;
pub mod ks;
pub mod layered;
pub mod live2d;
pub mod msg;
pub mod mstand;
mod motion_preview;
mod motion_scene;
pub mod motion_catalog;
pub mod names;
pub mod ops;
pub mod override_rules;
pub mod pe;
pub mod pimg;
pub mod pimg_io;
pub mod port;
pub mod psb;
mod psb_keys;
#[cfg(test)]
mod samples;
pub mod save;
pub mod scn;
pub mod sheet;
pub mod sinfo;
pub mod sli;
pub mod text;
pub mod tft;
pub mod tjs;
mod tjs2;
pub mod tjsdata;
pub mod tlg;
pub mod tlgqoi;
pub mod viewer;
pub mod xp3;

/// 依赖界面语言的测试一个一个来：界面语言是全进程共用的。
#[cfg(test)]
pub(crate) static UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "../test/samples_xp3.rs"]
mod samples_xp3;

#[cfg(test)]
#[path = "../test/samples_text.rs"]
mod samples_text;

#[cfg(test)]
#[path = "../test/samples_images.rs"]
mod samples_images;

#[cfg(test)]
#[path = "../test/samples_psb.rs"]
mod samples_psb;

#[cfg(test)]
#[path = "../test/samples_sheets.rs"]
mod samples_sheets;

#[cfg(test)]
#[path = "../test/samples_pimg.rs"]
mod samples_pimg;

#[cfg(test)]
#[path = "../test/samples_all.rs"]
mod samples_all;

#[cfg(test)]
#[path = "../test/samples_purestation.rs"]
mod samples_purestation;
#[cfg(test)]
#[path = "../test/samples_purestation_patch.rs"]
mod samples_purestation_patch;

/// 插件接口：直接调用和隔着 DLL 的接口调用，结果要一样。
#[cfg(test)]
mod plugin_tests {
    use vnab_core::plugin::verify::{Limits, verify};

    /// 小游戏（有 PIMG：分层图的合成、取单层也隔着接口比）。
    #[test]
    fn fixture_is_the_same_through_the_interface() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::game::tests::make("plugin");
        let r = verify(&crate::engine::KrkrEngine, crate::engine::PLUGIN, &t.0, Limits { per_folder: 100, previews: 100, pictures: 5 }).unwrap();
        assert!(r.previews > 5, "{r:?}");
    }

    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_are_the_same_through_the_interface() {
        for g in crate::samples::games() {
            let r = verify(&crate::engine::KrkrEngine, crate::engine::PLUGIN, &g, Limits::default());
            println!("{}: {r:?}", g.display());
            r.unwrap();
        }
    }
}
