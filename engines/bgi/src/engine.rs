//! BGI / Ethornell 引擎插件：PE 与目录识别、格式支持表、命令行与浏览入口。

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::arc;
use crate::browse::BgiGame;

/// BGI / Ethornell（Buriko General Interpreter）。
#[derive(Debug, Clone, Copy)]
pub struct BgiEngine;

register_engine!(BgiEngine);

/// 引擎可执行文件中的特征字符串（实测覆盖 x86 旧版至 x64 新版 BGI/Ethornell）。
const PE_REQUIRED: &[u8] = b"CompressedBG___";
const PE_CONFIRM: [&[u8]; 3] = [b"DSC FORMAT 1.00", b"Buriko General Interpreter", b"Ethornell"];

impl BgiEngine {
    /// 可执行文件是否命中 BGI / Ethornell 特征（供元信息扫描复用）。
    #[must_use]
    pub fn matches_pe(pe: &PeImage) -> bool {
        pe.has(PE_REQUIRED) && PE_CONFIRM.iter().any(|m| pe.has(m))
    }
}

impl Engine for BgiEngine {
    fn id(&self) -> &'static str {
        "bgi"
    }

    fn name(&self) -> &'static str {
        "BGI / Ethornell"
    }

    fn description(&self) -> String {
        tr!(
            "BGI / Ethornell 引擎（ARC 封包 / 脚本 / 翻译文本 / CBG 图片 / 动画 / 存档 / 数据表）",
            "BGI / Ethornell engine (ARC archives / scripts / translation text / CBG images / animations / saves / data tables)"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        Self::matches_pe(pe)
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let mut dirs = vec![dir.to_path_buf()];
        for sub in ["Archive", "archive", "data", "Data"] {
            let p = dir.join(sub);
            if p.is_dir() && !dirs.iter().any(|d| d.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy())) {
                dirs.push(p);
            }
        }
        let mut found: Vec<(String, &'static str)> = Vec::new();
        for d in dirs {
            let rd = match std::fs::read_dir(&d) {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(anyhow::Error::from(e).context(d.display().to_string())),
            };
            for entry in rd {
                let p = entry.with_context(|| d.display().to_string())?.path();
                if p.is_file()
                    && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("arc"))
                    && let Some(ver) = arc::probe_file(&p)?
                {
                    let rel = p.strip_prefix(dir).unwrap_or(&p).display().to_string();
                    found.push((rel, ver.0.label()));
                    break;
                }
            }
            if !found.is_empty() {
                break;
            }
        }
        Ok(found.first().map(|(rel, ver)| trf!("BGI 封包 {rel}（{ver}）", "BGI archive {rel} ({ver})")))
    }

    fn subdirs(&self) -> &'static [&'static str] {
        &["archive", "data", "userdata"]
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(BgiGame::open(root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(BgiGame::open_task(root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![
                ".arc",
                "head(\"PackFile    \")",
                "head(\"BURIKO ARC20\")",
                "head(\"HUNEXGGEFA10\")",
                "head(\"DSC FORMAT 1.00\")",
                "head(\"BSE 1.0\")",
                "head(\"SDC FORMAT 1.00\")",
            ],
            audio: vec!["head(\"bw  \")", ".ogg", ".wav"],
            image: vec!["head(\"CompressedBG___\")", "head(\"CompressedBG_MT\")", "head(\"BF_Movie\")", ".png", ".bmp"],
            script: vec![
                "head(\"BurikoCompiledScriptVer1.00\")",
                "._bp",
                "._bs",
                ".gdb",
                "head(\"BURIKO GDB 3.00\")",
                ".sud",
                "._bsi",
                "head(\"ANMDEF\")",
                "head(\"bwef    \")",
            ],
            video: vec![".mp4", ".mpg", ".wmv", ".avi", "<ffmpeg>"],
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

    #[test]
    fn support_table_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/support.md");
        if !path.is_file() {
            eprintln!("仓库不含文档，跳过比对");
            return;
        }
        let doc = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert!(doc.contains(vnab_core::engine::support_section(&BgiEngine).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn layout_evidence_detects_bgi_arc_only() {
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();
        assert!(BgiEngine.layout_evidence(&tmp).unwrap().is_none());

        // 非 BGI 的 .arc 文件不匹配
        std::fs::write(tmp.join("Archive").join("other.arc"), b"LINK000000000000").unwrap();
        assert!(BgiEngine.layout_evidence(&tmp).unwrap().is_none());

        // 写入合法 ARC2 封包后匹配
        let arc_path = tmp.join("Archive").join("data01000.arc");
        arc::pack_new(&arc_path, arc::Version::Arc2, &[("test", b"hello")]).unwrap();
        assert!(BgiEngine.layout_evidence(&tmp).unwrap().is_some());
        assert!(vnab_core::engine::by_id("bgi").is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
