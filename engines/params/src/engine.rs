//! `Engine` 实现：识别、格式支持表、设置、命令行、帮助、菜单。

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::browse::SettingField;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::browse::ParamsGame;

/// アトリエかぐや「params 系」引擎。
#[derive(Debug, Clone, Copy, Default)]
pub struct ParamsEngine;

/// 注册到 vnab 的插件实例。
pub static ENGINE: ParamsEngine = ParamsEngine;

/// 引擎显示名称。
pub const ENGINE_NAME: &str = "Atelier Kaguya params";

/// 引擎自己（Start.exe）引用的文件头标记：读 params.dat、message.dat 时比对的字符串。
/// 依据：各代 Start.exe 均含这两个 ASCII 串（`[SCR-PARAMS]` 用来校验 params.dat 的文件头，
/// `[SCR-MESSAGE]` 校验 message.dat）；没有游戏名、封包名之类的作品特有部分。
pub const PE_MARKERS: [&[u8]; 2] = [b"[SCR-PARAMS]", b"[SCR-MESSAGE]"];

/// params.dat 的文件头。
pub const PARAMS_HEAD: &[u8] = b"[SCR-PARAMS]";

impl Engine for ParamsEngine {
    fn id(&self) -> &'static str {
        "params"
    }

    fn name(&self) -> &'static str {
        ENGINE_NAME
    }

    fn description(&self) -> String {
        tr!(
            "アトリエかぐや「params 系」引擎：params.dat、LINK 封包、scr 脚本、message.dat、图片、存档",
            "Atelier Kaguya \"params\" engine: params.dat, LINK archives, scr scripts, message.dat, images, saves"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        PE_MARKERS.iter().all(|m| pe.has(m))
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        use std::io::Read;
        let p = dir.join("params.dat");
        let mut head = [0u8; 12];
        let ok = match std::fs::File::open(&p).and_then(|mut f| f.read_exact(&mut head)) {
            Ok(()) => head == PARAMS_HEAD,
            // 没有、或不到 12 字节：不是。别的错误报出来。
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::UnexpectedEof) => false,
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
        };
        Ok(ok.then(|| tr!("有 params.dat（文件头 [SCR-PARAMS]）", "params.dat present ([SCR-PARAMS] header)").to_owned()))
    }

    fn subdirs(&self) -> &'static [&'static str] {
        // 存档目录、工作目录。
        &["save", "save_chs", "workplace"]
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(ParamsGame::open(&ENGINE, root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(ParamsGame::open_task(&ENGINE, root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".arc", "head(\"LINK\")"],
            audio: vec![".ogg", "head(\"OggS\")", ".wav", "head(\"RIFF\")"],
            image: vec![
                ".bmp",
                "head(\"BM\")",
                ".ap",
                "head(\"AP\")",
                ".ap0",
                "head(\"AP-0\")",
                ".ap2",
                "head(\"AP-2\")",
                ".ap3",
                "head(\"AP-3\")",
                ".anm",
                "head(\"AN00\")",
                "head(\"AN10\")",
                "head(\"AN20\")",
                "head(\"AN21\")",
                ".plt",
                "head(\"PL00\")",
                "head(\"PL01\")",
                "head(\"PL10\")",
                "head(\"PL11\")",
                "head(\"PL20\")",
                "head(\"PL30\")",
                ".png",
            ],
            script: vec![
                ".scr",
                "head(\"[SCR-Ver5]\")",
                "head(\"[SCR-Ver5.1]\")",
                "head(\"[SCR-Ver5.2]\")",
                "head(\"[SCR-Ver5.3]\")",
                ".dat",
                "head(\"[SCR-MESSAGE]\")",
                "head(\"[SCR-PARAMS]\")",
            ],
            video: vec![".mpg", ".mpeg", ".wmv", ".avi", ".ymv", ".mp4", "<ffmpeg>"],
        }
    }

    fn settings(&self) -> Vec<SettingField> {
        Vec::new()
    }

    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        crate::cmd::run(args, task)
    }

    fn help(&self) -> String {
        crate::cmd::TOOL.help()
    }

    fn menu(&self) -> Vec<MenuEntry> {
        crate::cmd::menu::entries()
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
        assert!(doc.contains(vnab_core::engine::support_section(&crate::ENGINE).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn layout_evidence_needs_params_header() {
        let dir = std::env::temp_dir().join(format!("vnab-params-layout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(ENGINE.layout_evidence(&dir).unwrap().is_none());
        std::fs::write(dir.join("params.dat"), b"[SCR-PARAMS]v05.8").unwrap();
        assert!(ENGINE.layout_evidence(&dir).unwrap().is_some());
        std::fs::write(dir.join("params.dat"), b"something else").unwrap();
        assert!(ENGINE.layout_evidence(&dir).unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(vnab_core::engine::by_id("params").is_some());
        assert!(!ENGINE.menu().is_empty() && ENGINE.settings().is_empty() && ENGINE.help().contains("pak"));
    }

    /// 样本游戏的每个 Start.exe 都有引擎标记，识别结果是本引擎。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_identify() {
        for g in crate::samples::games() {
            let exe = g.join("Start.exe");
            if exe.is_file() {
                let pe = PeImage::open(&exe).unwrap().unwrap();
                assert!(ENGINE.pe_evidence(&pe), "{}", exe.display());
            }
            let id = vnab_core::engine::identify(&g, &Task::silent()).unwrap().unwrap();
            assert_eq!(id.engine.id(), "params", "{}", g.display());
            eprintln!("{} → {:?}", crate::samples::short(&g), id.evidence);
        }
    }
}
