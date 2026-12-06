//! vnab 的 EAGLS 引擎插件：PAK 封包、脚本、翻译文本、GR 图片、存档的解析、导出与回封，
//! 资源浏览后端、命令行与图库数据。

#[macro_use]
extern crate vnab_core;

// 测试里的解码器（插件里由宿主提供，见 `vnab_core::media`）。
#[cfg(test)]
extern crate vnab_media;

pub use vnab_core::{fsx, i18n};

pub mod browse;
pub mod classes;
pub mod cmd;
pub mod crypt;
pub mod engine;
pub mod exe;
pub mod gallery;
pub mod game;
pub mod gr;
pub mod images;
pub mod ini;
pub use vnab_kit::bytes as io;
pub mod ir;
pub mod layout;
pub mod merged;
pub mod movies;
pub mod msg;
pub mod pak;
pub mod png;
pub mod port;
pub mod port_scene;
pub mod port_text;
pub mod resource_notes;
pub mod resources;
#[cfg(test)]
mod samples;
pub mod save;
pub mod savevars;
pub mod screen;
pub mod script;
pub mod script_resources;
pub mod speaker;
pub mod text;
pub mod viewer;
pub mod vm;

/// 依赖界面语言的测试一个一个来：界面语言是全进程共用的。
#[cfg(test)]
pub(crate) static UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "../test/es_samples.rs"]
mod es_samples;

/// 插件接口：直接调用和隔着 DLL 的接口调用，结果要一样。
#[cfg(test)]
mod plugin_tests {
    use vnab_core::plugin::verify::{Limits, verify};

    #[test]
    fn synthetic_game_is_the_same_through_the_interface() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::browse::tests::make_game("eagls-plugin-verify");
        let dir = &t.0;
        let keys = crate::crypt::Keys::default();
        let mut header = crate::save::TEXT.to_vec();
        header.resize(crate::save::HEADER, 0);
        let slot_sav = crate::save::Save {
            header,
            blocks: vec![crate::save::Block::new(vec![0u8; 0xE4D90]), crate::save::Block::new(vec![0u8; 0xE4D90])],
            seed: 0x2A,
            tail: Vec::new(),
        }
        .build(&keys.index)
        .unwrap();
        crate::fsx::write(&dir.join("Save").join("Save001.sav"), &slot_sav).unwrap();

        let r = verify(&crate::engine::EaglsEngine, crate::engine::PLUGIN, dir, Limits::default());
        r.unwrap();
    }

    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_are_the_same_through_the_interface() {
        for g in crate::samples::games() {
            let r = verify(&crate::engine::EaglsEngine, crate::engine::PLUGIN, &g, Limits::default());
            println!("{}: {r:?}", g.display());
            r.unwrap();
        }
    }
}
