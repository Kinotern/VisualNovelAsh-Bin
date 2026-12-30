//! YU-RIS 引擎插件：识别、格式支持表、设置、命令行、浏览后端。

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::SettingField;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::browse::YurisGame;
use crate::game::{self, file_name};

/// YU-RIS 引擎插件。
#[derive(Debug, Clone, Copy)]
pub struct YurisEngine;

register_engine!(YurisEngine);

/// exe 里引擎自己引用的字符串（555 版 0x450A1D、0x463424；494 版同）：脚本文件名的格式和脚本清单的名字。
/// 加了壳的发行版 exe 把引擎本体原样附在各段之后，也要看那里。
const PE_MARKERS: [&[u8]; 2] = [b"ysbin\\yst%05d.ybn", b"ysbin\\yst_list.ybn"];

/// 引擎设置程序和引擎共用的设置文件（exe 里写死）。
const CONFIG: &str = crate::config::FILES[0];

impl Engine for YurisEngine {
    fn id(&self) -> &'static str {
        "yuris"
    }

    fn name(&self) -> &'static str {
        "YU-RIS"
    }

    fn description(&self) -> String {
        tr!(
            "YU-RIS 引擎（YPF 封包 / 脚本与数据表 / 翻译文本 / 图片 / 虚拟路径 / 存档 / 立绘与 CG）",
            "YU-RIS engine (YPF archives / scripts and tables / translation text / images / virtual paths / saves / sprites and CG)"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        PE_MARKERS.iter().all(|m| pe.has(m)) || PE_MARKERS.iter().all(|m| pe.overlay_has(m))
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let bad = || trf!("无法读取 {}", "cannot read {}", dir.display());
        let mut config = false;
        for e in std::fs::read_dir(dir).with_context(bad)? {
            config |= e.with_context(bad)?.file_name().to_string_lossy().eq_ignore_ascii_case(CONFIG);
        }
        if !config {
            return self.local_layout_evidence(dir);
        }
        let arc = game::archives(dir, None)?.into_iter().next();
        Ok(arc.map(|p| trf!("{CONFIG} 和封包 {}（YPF）", "{CONFIG} and the archive {} (YPF)", file_name(&p))))
    }

    fn local_layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        for e in std::fs::read_dir(dir)? {
            let p = e?.path();
            if p.is_file()
                && let Some(head) = game::ypf_prefix(&p)?
                && crate::ypf::is_ypf(&head)
                && let Some(version) = crate::io::u32_at(&head, 4)
                && (version == crate::ypf::PATCH_VERSION || (version == crate::version::Version::MEDIA_ONLY && file_name(&p).eq_ignore_ascii_case("cg.ypf")))
            {
                return Ok(Some(trf!("独立 YPF {version} 封包：{}", "standalone YPF {version} archive: {}", file_name(&p))));
            }
        }
        Ok(None)
    }

    fn subdirs(&self) -> &'static [&'static str] {
        &[game::PAC_DIR]
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(YurisGame::open(root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        task.check()?;
        Ok(Arc::new(YurisGame::open_task(root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".ypf"],
            audio: vec![".ogg", ".wav"],
            image: vec![".ycg", ".png", ".jpg", ".bmp", ".gif", ".webp"],
            script: vec![".ybn"],
            video: vec![".ymv", "<ffmpeg>"],
        }
    }

    fn settings(&self) -> Vec<SettingField> {
        crate::browse::settings()
    }

    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        crate::cmd::run(args, task)
    }

    fn help(&self) -> String {
        crate::cmd::TOOL.help()
    }

    fn menu(&self) -> Vec<MenuEntry> {
        crate::cmd::menu()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验本引擎格式支持表与仓库文档（若存在）一致。
    #[test]
    fn support_table_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/support.md");
        if !path.is_file() {
            eprintln!("仓库不含文档，跳过比对");
            return;
        }
        let doc = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert!(doc.contains(vnab_core::engine::support_section(&super::YurisEngine).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn layout_needs_config_and_an_archive() {
        let t = crate::game::tests::make("layout");
        assert!(YurisEngine.layout_evidence(&t.0).unwrap().is_none());
        std::fs::write(t.0.join("YSCFG.DAT"), b"x").unwrap();
        assert!(YurisEngine.layout_evidence(&t.0).unwrap().is_some());
        assert_eq!(vnab_core::engine::normalize_root(&t.0.join("pac")), t.0);
        assert!(vnab_core::engine::by_id("yuris").is_some());
    }

    /// 样本：PE 证据、识别结果都是这个引擎（含加壳的原版 exe）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
    fn samples_are_identified() {
        for g in crate::samples::games() {
            let id = vnab_core::engine::identify(&g, &Task::silent()).unwrap().unwrap();
            println!("{}: {} {:?}", g.display(), id.engine.id(), id.evidence);
            assert_eq!(id.engine.id(), "yuris");
            assert!(YurisEngine.layout_evidence(&g).unwrap().is_some(), "{}", g.display());
        }
    }
}
