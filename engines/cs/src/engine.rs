//! CatSystem2 引擎插件：识别、格式支持表、设置、命令行、交互菜单、打开游戏。

use std::path::Path;
use std::sync::Arc;

use vnab_core::Task;
use vnab_core::browse::SettingField;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

#[derive(Debug, Clone, Copy)]
pub struct CsEngine;

/// 注册到 vnab 的实例。
pub static ENGINE: CsEngine = CsEngine;

register_engine!(ENGINE);

impl Engine for CsEngine {
    fn id(&self) -> &'static str {
        "cs"
    }

    fn name(&self) -> &'static str {
        "CatSystem2"
    }

    fn description(&self) -> String {
        tr!(
            "CatSystem2：INT 封包 / HG 图片 / CST 剧本 / KCS 脚本 / ANM / FES / 数据表 / 存档 / 立绘",
            "CatSystem2: INT archives / HG images / CST scenes / KCS scripts / ANM / FES / data tables / saves / sprites"
        )
        .to_owned()
    }

    /// 引擎 exe 自己引用的字符串（CatSystem2 主程序实测）：
    /// * `CatScene`：CST 剧本的文件头，读剧本时比对（数据段里紧挨着出现两次）；
    /// * `config\startup.xml`：启动时读的配置（虚拟路径表）；`V_CODE2` / `KEY_CODE`：封包密钥所在的 PE 资源名
    ///   （`KEY_CODE` 旁边就是缺省 Blowfish 密钥 `windmill`）。
    ///
    /// 要求剧本签名 + 配置 / 密钥资源名之一，不看游戏标题或文件名。
    fn pe_evidence(&self, pe: &PeImage) -> bool {
        pe.has(b"CatScene") && (pe.has(b"config\\startup.xml") || pe.has(b"V_CODE2"))
    }

    /// 目录布局：根目录里有文件头为 `KIF\0` 的 .int 封包，并有引擎的配置（`config\startup.xml` 或 `config.int`）。
    fn layout_evidence(&self, dir: &Path) -> anyhow::Result<Option<String>> {
        let has_config = dir.join("config").join("startup.xml").is_file() || dir.join("config.int").is_file();
        if !has_config {
            return Ok(None);
        }
        let arcs = crate::game::archives(dir)?;
        if arcs.is_empty() {
            return Ok(None);
        }
        Ok(Some(tr!(
            format!("{} 个 KIF 封包（.int）+ config\\startup.xml / config.int", arcs.len()),
            format!("{} KIF {} (.int) + config\\startup.xml / config.int", arcs.len(), vnab_core::log::noun(arcs.len(), "archives"))
        )))
    }

    fn subdirs(&self) -> &'static [&'static str] {
        &["config"]
    }

    fn open(&self, root: &Path) -> anyhow::Result<Arc<dyn Game>> {
        Ok(Arc::new(crate::browse::CsGame::new(&ENGINE, root, None)))
    }

    fn open_task(&self, root: &Path, task: &Task) -> anyhow::Result<Arc<dyn Game>> {
        Ok(Arc::new(crate::browse::CsGame::open_task(&ENGINE, root, None, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".int", "head(\"KIF\\0\")"],
            audio: vec![".ogg", ".wav"],
            image: vec![".hg3", "head(\"HG-3\")", ".hg2", "head(\"HG-2\")", ".anm", "head(\"ANM\\0\")", ".png", ".psz", "head(\"PSZ\\0\")"],
            script: vec![
                ".cst",
                "head(\"CatScene\")",
                ".kcs",
                "head(\"KCS\\0\")",
                ".fes",
                "head(\"FES\\0\")",
                ".qdb",
                "head(\"KCDB\")",
                ".kx2",
                "head(\"KX2\\0\")",
                ".set",
                ".csv",
                ".dat",
                ".lpb",
                "head(\"LPD\\0\")",
                "head(\"CSS\\0\")",
            ],
            video: vec![".mpg", ".wmv", ".avi", ".mp4", "<ffmpeg>"],
        }
    }

    fn settings(&self) -> Vec<SettingField> {
        crate::browse::settings()
    }

    fn run(&self, args: &[String], task: &Task) -> anyhow::Result<()> {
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

    /// 验证本引擎格式支持表与仓库文档（若存在）一致。
    #[test]
    fn support_table_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/support.md");
        if !path.is_file() {
            eprintln!("仓库不含文档，跳过比对");
            return;
        }
        let doc = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert!(doc.contains(vnab_core::engine::support_section(&super::ENGINE).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn registered() {
        assert!(vnab_core::engine::by_id("cs").is_some());
        assert!(!ENGINE.menu().is_empty());
        assert!(ENGINE.help().contains("vnab cs scr export"));
    }

    /// 样本游戏：exe 有引擎特征，目录布局也认，识别结果是 cs。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_identify() {
        for root in crate::samples::games() {
            let exes = crate::int::game_exes(&root).unwrap();
            assert!(exes.iter().filter_map(|e| PeImage::open(e).ok().flatten()).any(|pe| ENGINE.pe_evidence(&pe)), "{}", root.display());
            assert!(ENGINE.layout_evidence(&root).unwrap().is_some());
            let id = vnab_core::engine::identify(&root, &Task::silent()).unwrap().unwrap();
            assert_eq!(id.engine.id(), "cs");
            assert_eq!(id.root, root);
            let id = vnab_core::engine::identify(&root.join("config"), &Task::silent()).unwrap().unwrap();
            assert_eq!(id.root, root);
        }
    }
}
