//! EAGLS 引擎插件：识别、格式支持表、设置、命令行、浏览后端。

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::SettingField;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::browse::EaglsGame;
use crate::pak;

/// EAGLS（TechArts / SQUEEZ / OLE-M 等）。
#[derive(Debug, Clone, Copy)]
pub struct EaglsEngine;

register_engine!(EaglsEngine);

/// exe 里引擎自己引用的字符串：
/// - `EAGLS.INI`：引擎读的配置文件名（窗口、画面大小、调试开关都在里面）；
/// - `OverFlowStackSubRoutinePointer`：脚本解释器 `{` 嵌套超过 16 层时的报错。
const PE_MARKERS: [&[u8]; 2] = crate::exe::MARKERS;

/// 引擎的配置文件名（exe 里写死的，不是游戏取的名字）。
const CONFIG: &str = "EAGLS.INI";

/// `NAME.idx` 是不是引擎的索引：长度是引擎写死的三种之一（[`pak::Index::shape_of`]），而且用引擎的索引密钥解得开（[`pak::Index::parse`] 逐行核对）。
fn engine_index(p: &Path) -> Result<bool> {
    let bytes = std::fs::read(p).with_context(|| p.display().to_string())?;
    Ok(pak::Index::shape_of(bytes.len()).is_ok() && pak::Index::parse(&bytes, crate::exe::INDEX_KEY).is_ok())
}

/// 目录本身和它的一层子目录里，有配对 `.pak` 的引擎索引。目录读不了报错。
fn paired_index(dir: &Path) -> Result<Option<String>> {
    for p in crate::game::archives(dir, None)? {
        if engine_index(&p)? {
            return Ok(Some(p.strip_prefix(dir).unwrap_or(&p).display().to_string()));
        }
    }
    Ok(None)
}

impl Engine for EaglsEngine {
    fn id(&self) -> &'static str {
        "eagls"
    }

    fn name(&self) -> &'static str {
        "EAGLS"
    }

    fn description(&self) -> String {
        tr!(
            "EAGLS 引擎（PAK 封包 / 脚本 / 翻译文本 / GR 图片 / 存档 / 立绘）",
            "EAGLS engine (PAK archives / scripts / translation text / GR images / saves / sprites)"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        PE_MARKERS.iter().all(|m| pe.has(m))
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let mut has_config = false;
        for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
            has_config |= e.with_context(|| dir.display().to_string())?.file_name().to_string_lossy().eq_ignore_ascii_case(CONFIG);
        }
        if !has_config {
            return Ok(None);
        }
        Ok(paired_index(dir)?.map(|idx| trf!("{CONFIG} 和封包 {idx}（.idx + .pak）", "{CONFIG} and the archive {idx} (.idx + .pak)")))
    }

    fn subdirs(&self) -> &'static [&'static str] {
        &["script", "cg", "wave", "movie"]
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(EaglsGame::open(root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(EaglsGame::open_task(root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".idx", ".pak"],
            audio: vec![".ogg", ".wav"],
            image: vec![".gr", ".bmp", ".png"],
            script: vec![".dat"],
            video: vec!["<ffmpeg>"],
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

    fn settings(&self) -> Vec<SettingField> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证本引擎格式支持表与仓库文档（若存在）一致。
    #[test]
    fn support_table_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/support.md");
        if !path.is_file() {
            eprintln!("仓库不含文档，跳过比对");
            return;
        }
        let doc = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert!(doc.contains(vnab_core::engine::support_section(&super::EaglsEngine).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn engine_has_no_per_engine_settings() {
        let fields = EaglsEngine.settings();
        assert!(fields.is_empty());
        let s = vnab_core::browse::EngineSettings::new();
        vnab_core::browse::check_settings(&fields, &s).unwrap();
    }

    #[test]
    fn layout_needs_config_and_a_shaped_index() {
        let t = crate::browse::tests::make_game("layout");
        assert!(EaglsEngine.layout_evidence(&t.0).unwrap().is_some());
        // 没有 EAGLS.INI：不算。
        std::fs::remove_file(t.0.join(CONFIG)).unwrap();
        assert!(EaglsEngine.layout_evidence(&t.0).unwrap().is_none());
        // 索引不是引擎的长度：不算。
        let t = crate::browse::tests::make_game("layout2");
        let idx = t.0.join("Script").join("SC.idx");
        let b = std::fs::read(&idx).unwrap();
        std::fs::write(&idx, &b[..b.len() - 40]).unwrap();
        std::fs::write(t.0.join("CG").join("PIC.idx"), b"x").unwrap();
        assert!(EaglsEngine.layout_evidence(&t.0).unwrap().is_none());
        assert!(vnab_core::engine::by_id("eagls").is_some());
    }

    /// 样本 exe：PE 证据都认得出；游戏目录的目录证据也成立；识别结果是这个引擎。
    #[test]
    #[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
    fn samples_are_identified() {
        let mut exes = 0;
        for g in crate::samples::games() {
            let hits: Vec<_> = crate::samples::find(&g, "exe")
                .into_iter()
                .filter(|p| p.parent() == Some(g.as_path()))
                .filter_map(|p| PeImage::open(&p).ok().flatten())
                .filter(|pe| EaglsEngine.pe_evidence(pe))
                .collect();
            assert!(!hits.is_empty(), "{}", g.display());
            exes += hits.len();
            assert!(EaglsEngine.layout_evidence(&g).unwrap().is_some(), "{}", g.display());
            let id = vnab_core::engine::identify(&g, &Task::silent()).unwrap().unwrap();
            assert_eq!(id.engine.id(), "eagls");
        }
        assert!(exes >= 20, "{exes}");
    }
}
