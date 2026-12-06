//! vnab 的 BGI / Ethornell 引擎插件：
//! ARC1/ARC2/HUNEXGGEFA10 封包、DSC/BSE/SDC 压缩加密、CBG v1/v2/MT 与原始图、
//! BF_Movie 动画、BW 音频、v1 编译脚本与 `_bp` 紧凑脚本、零漂移双行翻译回注、
//! BGI.gdb/BSI/ANMDEF/ScenarioDB/StringsDB 数据表、图库查看器与移植数据包。

#[macro_use]
extern crate vnab_core;

#[cfg(test)]
extern crate vnab_media;

pub mod arc;
pub mod audio;
pub mod bm;
pub mod browse;
pub mod cmd;
pub mod codec;
pub mod data;
pub mod engine;
pub mod game;
pub mod images;
pub mod ir;
pub mod msg;
pub mod port;
pub mod script;
pub mod viewer;

#[cfg(test)]
pub(crate) static UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "../test/samples.rs"]
mod samples;

#[cfg(test)]
mod plugin_tests {
    use vnab_core::plugin::verify::{Limits, verify};

    #[test]
    fn synthetic_game_is_the_same_through_the_interface() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_plugin_verify_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        let frame = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![128; 4 * 4 * 4], delay_ms: 0 };
        let cbg = crate::images::encode_cbg_v1(&frame, 32, None).unwrap();
        let src = "#v1\n#encoding cp932\n\tpush_string(\"テスト\");\n\tf_140();\n\tf_01b();\n";
        let scr = crate::script::v1::assemble(src, None).unwrap();

        let members: Vec<(&str, &[u8])> = vec![("main", scr.as_slice()), ("bg01", cbg.as_slice())];
        crate::arc::pack_new(&tmp.join("Archive").join("data01000.arc"), crate::arc::Version::Arc2, &members).unwrap();

        let r = verify(&crate::engine::BgiEngine, crate::engine::PLUGIN, &tmp, Limits::default());
        let _ = std::fs::remove_dir_all(&tmp);
        r.unwrap();
    }
}
