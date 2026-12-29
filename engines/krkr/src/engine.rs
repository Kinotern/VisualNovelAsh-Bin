//! KiriKiri 引擎插件：识别、格式支持表、设置、命令行、浏览后端。

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::browse::KrkrGame;
use crate::game;

/// KiriKiri 引擎插件。
#[derive(Debug, Clone, Copy)]
pub struct KrkrEngine;

register_engine!(KrkrEngine);

/// exe 里引擎自己的类名（吉里吉里 2 和 Z 都有）。
const PE_MARKER: &[u8] = b"tTVPXP3Archive";

impl Engine for KrkrEngine {
    fn id(&self) -> &'static str {
        "krkr"
    }

    fn name(&self) -> &'static str {
        "KiriKiri"
    }

    fn description(&self) -> String {
        tr!(
            "KiriKiri 2 / Z 引擎（XP3 封包 / TJS2、KAG、SCN 脚本 / 翻译文本 / TLG、PIMG 图片 / Live2D、E-mote / 虚拟路径 / 立绘与 CG）",
            "KiriKiri 2 / Z engine (XP3 archives / TJS2, KAG, SCN scripts / translation text / TLG, PIMG images / Live2D, E-mote / virtual paths / sprites and CG)"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        // 插件里也引用这个名字；引擎本体是主程序，还导出插件接口。
        pe.has(PE_MARKER) && (pe.has(b"TVP(KIRIKIRI)") || pe.has(b"TVPGetFunctionExporter"))
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let arc = game::archives(dir, &dir.join("workplace"))?.into_iter().next();
        Ok(arc.map(|p| trf!("封包 {}（XP3）", "the archive {} (XP3)", game::file_name(&p))))
    }

    fn local_layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && crate::xp3::is_xp3(&entry.path()) {
                return Ok(Some(trf!("本层 XP3 封包 {}", "local XP3 archive {}", game::file_name(&entry.path()))));
            }
        }
        Ok(None)
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(KrkrGame::open(root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(KrkrGame::open_task(root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".xp3", "head(\"XP3\\r\\n\")"],
            audio: vec![".ogg", ".opus", ".wav"],
            image: vec![".tlg", ".pimg", ".pbd", ".dref", ".png", ".jpg", ".bmp", ".gif", ".webp", ".ktx", ".l2d"],
            script: vec![".ks", ".tjs", ".scn", ".psb", ".txt", ".csv", ".stand", ".sinfo"],
            video: vec![".amv", "<ffmpeg>"],
        }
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
        assert!(doc.contains(vnab_core::engine::support_section(&super::KrkrEngine).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn layout_needs_an_archive() {
        let t = crate::samples::TempDir::new("layout");
        assert!(KrkrEngine.layout_evidence(&t.0).unwrap().is_none());
        let probe = [7u8; 100];
        crate::xp3::tests::create(&[("a.bin", &probe, false)], &crate::keys::Scheme::Plain, &t.0.join("arc").join("x.dat"));
        assert!(KrkrEngine.layout_evidence(&t.0).unwrap().is_some());
        assert!(KrkrEngine.local_layout_evidence(&t.0).unwrap().is_none());
        std::fs::copy(t.0.join("arc/x.dat"), t.0.join("data.xp3")).unwrap();
        assert!(KrkrEngine.local_layout_evidence(&t.0).unwrap().is_some());
        assert!(vnab_core::engine::by_id("krkr").is_some());
    }

    #[test]
    #[ignore = "requires mixed Tricolour installation (VNAB_TRICOLOUR)"]
    fn tricolour_parent_keeps_its_own_archives() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
        let id = vnab_core::engine::identify(&root, &Task::silent())?.ok_or_else(|| anyhow::anyhow!("KiriKiri root missing"))?;
        assert_eq!(id.root, root);
        assert_eq!(id.engine.id(), "krkr");
        assert!(KrkrEngine.local_layout_evidence(&root)?.is_some());
        let files = game::archives(&root, &root.join("workplace"))?;
        assert!(!files.is_empty());
        assert!(files.iter().all(|p| !p.starts_with(root.join("TricolourLovestoryCE")) && !p.starts_with(root.join("TricolourLovestoryFuturo"))));
        println!("Tricolour KiriKiri root: {} archives, no Unity child resources", files.len());
        Ok(())
    }

    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_are_identified() {
        for g in crate::samples::games() {
            let id = vnab_core::engine::identify(&g, &Task::silent()).unwrap().unwrap();
            println!("{}: {} {:?}", g.display(), id.engine.id(), id.evidence);
            assert_eq!(id.engine.id(), "krkr");
        }
    }
}
