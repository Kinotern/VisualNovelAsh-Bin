//! vnab 的 YU-RIS 引擎插件：YPF 封包、YBN 脚本与数据表、翻译文本、图片、影片、存档的解析、导出与回封，
//! 资源浏览后端与命令行。

#[macro_use]
extern crate vnab_core;

// 测试里的解码器（插件里由宿主提供，见 `vnab_core::media`）。
#[cfg(test)]
extern crate vnab_media;

pub use vnab_core::{fsx, i18n};

pub mod asm;
pub mod assets;
pub mod browse;
pub mod chars;
pub mod cmd;
pub mod config;
pub mod engine;
pub mod eris;
pub mod exe;
pub mod expr;
pub mod flow;
pub mod game;
pub mod images;
pub mod io;
pub mod ir;
mod lha;
pub mod movies;
pub mod msg;
pub mod ops;
pub mod port;
#[cfg(test)]
mod samples;
pub mod save;
pub mod script;
pub mod tables;
pub mod version;
pub mod viewer;
pub mod ypf;

#[cfg(test)]
#[path = "../test/samples_ypf.rs"]
mod samples_ypf;

#[cfg(test)]
#[path = "../test/samples_script.rs"]
mod samples_script;

#[cfg(test)]
#[path = "../test/samples_assets.rs"]
mod samples_assets;

/// 依赖界面语言的测试一个一个来：界面语言是全进程共用的。
#[cfg(test)]
pub(crate) static UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "../test/samples_all.rs"]
mod samples_all;

/// 插件接口：直接调用和隔着 DLL 的接口调用，结果要一样。
#[cfg(test)]
mod plugin_tests {
    use vnab_core::plugin::verify::{Limits, verify};

    /// 合成小游戏：封包、脚本、数据表、图片、声音、YMV、存档、配置文件与二进制文件通过插件接口校验与直接调用完全一致。
    #[test]
    fn fixture_is_the_same_through_the_interface() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::game::tests::make("plugin");
        let dir = &t.0;
        crate::assets::tests::pack(&dir.join("pac").join("movie.ypf"), &[("mv\\op.ymv", &crate::movies::tests::sample())]);
        std::fs::create_dir_all(dir.join("savedata")).unwrap();
        let sv = crate::save::tests::sample(crate::ypf::Codec::Snappy, true);
        std::fs::write(dir.join("savedata").join("save00001.sd"), sv.build().unwrap()).unwrap();
        std::fs::write(dir.join("YSCFG.DAT"), [1u8; 128]).unwrap();
        let r = verify(&crate::engine::YurisEngine, crate::engine::PLUGIN, dir, Limits { per_folder: 100, previews: 100, pictures: 5 }).unwrap();
        assert!(r.previews > 5, "{r:?}");
    }

    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_are_the_same_through_the_interface() {
        for g in crate::samples::games() {
            let r = verify(&crate::engine::YurisEngine, crate::engine::PLUGIN, &g, Limits::default());
            println!("{}: {r:?}", g.display());
            r.unwrap();
        }
    }
}
