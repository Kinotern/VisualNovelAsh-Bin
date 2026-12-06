//! vnab 引擎插件：アトリエかぐや「params 系」引擎。
//!
//! 库模块（archive / link / params / scr / msg / pic / save …）实现各格式解析与逐字节往返；
//! [`engine`] 实现 `vnab_core::engine::Engine`，[`cmd`] 是命令行，[`browse`] 是资源浏览后端，
//! [`gallery`] 是立绘查看器的数据。

#[macro_use]
extern crate vnab_core;

// 测试里的解码器（插件里由宿主提供，见 `vnab_core::media`）。
#[cfg(test)]
extern crate vnab_media;

pub use vnab_core::{fsx, i18n};

pub mod archive;
pub mod browse;
pub mod cache;
pub mod cmd;
pub mod compose;
pub mod compress;
pub mod engine;
pub mod exe;
pub mod gallery;
pub use vnab_kit::bytes as io;
pub mod keyed;
pub mod link;
pub mod msg;
pub mod params;
pub mod pic;
pub mod port;
pub mod res;
#[cfg(test)]
pub(crate) mod samples;
pub mod save;
pub mod scr;
pub mod text;
pub use vnab_kit::tomlfmt;
pub mod vars;

pub use engine::{ENGINE, ParamsEngine};

register_engine!(ENGINE);

/// 测试共用的锁：界面语言是全局的，几个测试同时切语言会互相干扰。
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 插件接口：直接调用和隔着 DLL 的接口调用，结果要一样。
#[cfg(test)]
mod plugin_tests {
    use vnab_core::plugin::verify::{Limits, verify};

    #[test]
    fn synthetic_game_is_the_same_through_the_interface() {
        let _ui = crate::test_lock();
        let tmp = crate::samples::Temp::new("verify-synth");
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("Save")).unwrap();

        let p = crate::params::Params {
            header: "[SCR-PARAMS]v05.4".into(),
            system: crate::params::GameSystem {
                width: 800,
                height: 600,
                slots: vec![0; 4],
                key: vec![0x5A; 32],
                settings_present: Some([false; 3]),
                ..Default::default()
            },
            pattern: crate::params::Pattern {
                items: vec![crate::params::PatternItem { name: "ui".into(), files: Some(vec!["bgd:\\ui.ap2".into()]), ..Default::default() }],
                layer_sets: vec![vec![0]],
                ..Default::default()
            },
            label_xor_key: 0,
            scene_labels: vec![],
        };
        std::fs::write(root.join("params.dat"), crate::params::write(&p, crate::text::Codepage::Cp932).unwrap()).unwrap();

        let msg = crate::msg::MessageFile {
            version: b"4.0".to_vec(),
            encrypted: 0,
            key: 0,
            legacy: None,
            names: vec![b"Hero".to_vec()],
            choices: vec![],
            bodies: vec![crate::msg::Body { text: b"hello".to_vec(), voices: vec![], extra: vec![] }],
            commands: vec![crate::msg::Command { name: 0, bodies: vec![0] }],
            trailing: vec![],
        };
        std::fs::write(root.join("message.dat"), msg.build().unwrap()).unwrap();

        let scr_bytes = crate::scr::Script {
            header: "[SCR-Ver5.3]".into(),
            code: vec![crate::scr::Instruction { offset: 0, op: crate::scr::Op::End }],
            saves: vec![],
            layer_offsets: vec![],
            layer_data: vec![],
        }
        .build(crate::scr::SoundLayout { first: 0, second: 0 })
        .unwrap();
        let mut scr_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for n in ["a.scr", "sub\\b.scr"] {
            let nr = scr_arc.encode_name(n).unwrap();
            scr_arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("scr.arc"), scr_arc.build(&[&scr_bytes, &scr_bytes]).unwrap()).unwrap();

        let mut ap2 = b"AP-2".to_vec();
        for v in [3i32, 4, 2, 1, 24] {
            ap2.extend(v.to_le_bytes());
        }
        ap2.extend([10u8, 20, 30, 255, 40, 50, 60, 255]);
        let mut pl00 = b"PL00".to_vec();
        pl00.extend(1u16.to_le_bytes());
        for v in [0i32, 0, 2, 1, 0, 0, 2, 1, 4] {
            pl00.extend(v.to_le_bytes());
        }
        pl00.extend([1u8, 2, 3, 255, 4, 5, 6, 255]);
        let wav = vnab_media::audio::encode_wav_pcm16(&vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.0; 8]], loop_range: None }).unwrap();
        let mut bgd_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for n in ["ui.ap2", "fx.plt", "se.wav"] {
            let nr = bgd_arc.encode_name(n).unwrap();
            bgd_arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("bgd.arc"), bgd_arc.build(&[&ap2, &pl00, &wav]).unwrap()).unwrap();

        std::fs::write(root.join("Start.exe"), b"MZ[SCR-PARAMS][SCR-MESSAGE]").unwrap();
        std::fs::write(root.join("helper.dll"), b"MZ").unwrap();
        std::fs::write(root.join("Save").join("save0001_01.dat"), b"x").unwrap();

        let limits = Limits { per_folder: 20, previews: 200, pictures: 20 };
        let compared = verify(&crate::ENGINE, crate::PLUGIN, &root, limits).unwrap();
        assert!(compared.folders >= 4 && compared.previews >= 6, "{compared:?}");
    }

    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_are_the_same_through_the_interface() {
        for g in crate::samples::games() {
            let r = verify(&crate::ENGINE, crate::PLUGIN, &g, Limits::default());
            println!("{}: {r:?}", g.display());
            r.unwrap();
        }
    }
}
