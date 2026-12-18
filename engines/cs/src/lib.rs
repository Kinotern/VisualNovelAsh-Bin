//! vnab 的 CatSystem2 引擎插件：资源的解析、导出与回封（库模块逐字节往返），
//! 资源浏览后端（[`browse`]）、立绘数据（[`viewer`]）、命令行（[`cmd`]）、脚本 IR（[`ir`]）。

#[macro_use]
extern crate vnab_core;

// 测试里的解码器（插件里由宿主提供，见 `vnab_core::media`）。
#[cfg(test)]
extern crate vnab_media;

pub use vnab_core::{fsx, i18n};

pub mod anm;
pub mod boot;
mod background_roster;
pub mod browse;
pub mod cglist;
pub mod charlist;
pub mod cmd;
pub mod cst;
pub mod cstl;
pub mod csv;
pub mod engine;
pub mod fes;
pub mod gallery;
mod gallery_sources;
pub mod game;
pub mod hg;
pub mod int;
pub use vnab_kit::bytes as io;
pub mod ir;
pub mod kcs;
pub mod kinds;
pub mod kx2;
pub mod lip;
pub mod markup;
pub mod merged;
pub mod model_binding;
pub mod model_gallery;
pub mod mixed_selector;
pub mod picture;
pub mod picwork;
pub mod port;
mod psb;
pub mod qdb;
pub mod refs;
pub mod resnotes;
#[cfg(test)]
mod samples;
#[cfg(test)]
mod compatibility_samples;
#[cfg(test)]
mod ss_audit;
#[cfg(test)]
mod cs_coverage;
mod charlist3;
pub mod save;
pub mod set;
pub mod stand;
pub mod tag;
pub mod tables;
pub mod text;
pub use vnab_kit::tomlfmt;
pub mod viewer;
pub mod vpath;
pub mod xml;

/// “N 量词名词”：中文用自己的量词（`3 张图`、`12 条`），英文给复数、数量是 1 时给单数（[`vnab_core::log::noun`]）。
/// 量词是“个”的用 [`vnab_core::log::items`]。
pub(crate) fn many(n: usize, zh: &str, en_plural: &str) -> String {
    let c = vnab_core::log::count(n);
    if vnab_core::i18n::zh() { format!("{c} {zh}") } else { format!("{c} {}", vnab_core::log::noun(n, en_plural)) }
}

/// 依赖界面语言的测试一个一个来：界面语言是全进程共用的。
#[cfg(test)]
pub(crate) static UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 插件接口：直接调用和隔着 DLL 的接口调用，结果要一样。
#[cfg(test)]
mod plugin_tests {
    use vnab_core::plugin::verify::{Limits, verify};

    #[test]
    fn synthetic_game_is_the_same_through_the_interface() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tmp = crate::samples::temp_dir("verify-synth");
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("save")).unwrap();

        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(root.join("helper.dll"), b"MZ").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
             <document><INT>\
             <int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00>\
             <int01><name>scene</name><int>scene.int</int><ext>cst</ext><dir>scene</dir></int01>\
             <int02><name>pcm</name><int>pcm.int</int><ext>ogg</ext><dir>pcm</dir></int02>\
             </INT>\
             <SOUNDGROUP><group00><id>0</id><type>voice</type></group00></SOUNDGROUP>\
             <VOICE><v00><head>ak</head><int>pcm</int><voice>あかね</voice><group>0</group></v00></VOICE>\
             </document>",
        )
        .unwrap();

        let (hg_bytes, _) = crate::hg::tests::synth(crate::hg::Version::Hg3(0x300), &[(4, 4)]);
        let png_bytes = crate::hg::png_encode(&[255, 0, 0, 255], 1, 1).unwrap();
        let image_arc = crate::int::Archive::build(
            &[("spr.hg3".into(), hg_bytes.clone()), ("ui.png".into(), png_bytes), ("sub\\nested.hg3".into(), hg_bytes)],
            crate::int::Layout::Plain,
            None,
        )
        .unwrap();
        std::fs::write(root.join("image.int"), image_arc).unwrap();

        let scene = crate::cst::Scene::new(
            vec![crate::cst::Record::Name("あかね".into()), crate::cst::Record::Message("こんにちは".into()), crate::cst::Record::Input],
            crate::text::Codepage::Cp932,
        )
        .build()
        .unwrap();
        let scene_arc =
            crate::int::Archive::build(&[("s01.cst".into(), scene), ("tbl.csv".into(), b"1,2\r\n".to_vec())], crate::int::Layout::Plain, None).unwrap();
        std::fs::write(root.join("scene.int"), scene_arc).unwrap();

        let wav = vnab_media::audio::encode_wav_pcm16(&vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.0, 0.25, -0.25, 0.0]], loop_range: None })
            .unwrap();
        let pcm_arc = crate::int::Archive::build(&[("se.wav".into(), wav)], crate::int::Layout::Plain, None).unwrap();
        std::fs::write(root.join("pcm.int"), pcm_arc).unwrap();

        let body: Vec<u8> = [&512u32.to_le_bytes()[..], &4u32.to_le_bytes(), b"hi\0\0"].concat();
        let packed = crate::fes::deflate(&body);
        let mut save_bytes = b"CSS\0".to_vec();
        for v in [packed.len() as u32, body.len() as u32, 0] {
            save_bytes.extend(v.to_le_bytes());
        }
        save_bytes.extend(packed);
        std::fs::write(root.join("save").join("save0000.dat"), save_bytes).unwrap();

        let limits = Limits { per_folder: 20, previews: 200, pictures: 20 };
        let compared = verify(&crate::engine::ENGINE, crate::engine::PLUGIN, &root, limits).unwrap();
        assert!(compared.folders >= 4 && compared.previews >= 6, "{compared:?}");
    }

    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_are_the_same_through_the_interface() {
        for g in crate::samples::games() {
            let r = verify(&crate::engine::ENGINE, crate::engine::PLUGIN, &g, Limits::default());
            println!("{}: {r:?}", g.display());
            r.unwrap();
        }
    }
}
