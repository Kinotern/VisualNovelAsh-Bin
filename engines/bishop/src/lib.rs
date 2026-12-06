//! vnab 的 BISHOP（BSX / BSXScript 3.3）引擎插件：
//! `BSArc` v1/v2/v3 封包与无损回封、`BSS-Graphics` / `BSS-Composition` 图像编解码与分层预览、
//! `BSXScript 3.3` 反汇编与保持字节码 MD5 不变的译文回注、8 槽 9 前缀原生 VFS、
//! `cg.dat` / `scene.dat` / `bsxx.ini` / `bsxx.cfg` / `save` 解析、图库查看器与 `vnab-port` v2 导出。

#[macro_use]
extern crate vnab_core;

#[cfg(test)]
extern crate vnab_media;

pub mod browse;
pub mod bsa;
pub mod bsg;
pub mod bsx;
pub mod cmd;
pub mod data;
pub mod engine;
pub mod game;
pub mod msg;
pub mod port;
pub mod viewer;

#[cfg(test)]
pub(crate) static UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "../test/samples.rs"]
mod samples;

#[cfg(test)]
mod plugin_tests {
    use vnab_core::browse::Frame;
    use vnab_core::plugin::verify::{Limits, verify};

    #[test]
    fn synthetic_game_is_the_same_through_the_interface() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_plugin_verify_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let frame = Frame { width: 4, height: 4, channels: 4, pixels: vec![160; 4 * 4 * 4], delay_ms: 0 };
        let bsg_bytes = crate::bsg::encode_bsg_mode1(&frame, None).unwrap();
        let comp_bytes = crate::bsg::encode_single_layer_composition(&frame, 8, 8, 2, 2).unwrap();
        crate::bsa::pack(
            &tmp.join("Graphics.bsa"),
            crate::bsa::Version::V3,
            &[("bg/bg01.bsg", bsg_bytes.as_slice()), ("ev/ev01.bsg", comp_bytes.as_slice()), ("ev/alias01.link", b"bg01\r\n")],
        )
        .unwrap();
        crate::bsa::pack(&tmp.join("define.bsa"), crate::bsa::Version::V3, &[("scene_name.db", "{\n  \"L00_001\": \"テスト場面\"\n}\n".as_bytes())]).unwrap();

        let script = crate::bsx::build_synthetic_script(&["L00_001"], &["芳乃"], &["「おはよう」"]);
        std::fs::write(tmp.join("bsxx.dat"), &script).unwrap();

        let ini = crate::data::BsxxIni {
            mutex_name: "TEST@BISHOP".into(),
            window_title: "テスト作品".into(),
            hero_surname: "大和".into(),
            hero_given_name: "花咲夜".into(),
            flags: [1, 3, 1, 0],
            timeout_ms: 2000,
            feature_mask: 0,
        };
        std::fs::write(tmp.join("bsxx.ini"), ini.encode()).unwrap();
        std::fs::write(tmp.join("bsxx.cfg"), b"[main window]\nwidth = 1024\nheight = 768\n").unwrap();
        std::fs::write(tmp.join("scene.dat"), "0,0,L00_001,,bg01,label_00_001\n").unwrap();

        let cg_bytes = crate::data::CgDat::synthetic_v2(&["bg01"]);
        std::fs::write(tmp.join("cg.dat"), &cg_bytes).unwrap();

        let r = verify(&crate::engine::BishopEngine, crate::engine::PLUGIN, &tmp, Limits::default());
        let _ = std::fs::remove_dir_all(&tmp);
        r.unwrap();
    }
}
