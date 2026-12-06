//! BISHOP 引擎注册入口：实现 [`vnab_core::engine::Engine`] 并经 [`register_engine!`] 暴露给宿主。

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::browse::BishopGame;
use crate::{bsa, bsx};

/// BISHOP 引擎插件实例。
pub struct BishopEngine;

register_engine!(BishopEngine);

/// 主程序 PE `.rdata` 中必含的封包魔数标记。
const PE_REQUIRED: &[u8] = b"BSArc";
/// 辅助确认标记（命中任一即可排除误判）。
const PE_CONFIRM: [&[u8]; 3] = [b"BSS-Graphics", b"BSS-Composition", b"BSXScript 3.3"];

impl BishopEngine {
    /// 判断 PE 映像是否属于 BISHOP 引擎（不硬编码任何 exe 文件名）。
    #[must_use]
    pub fn matches_pe(pe: &PeImage) -> bool {
        pe.has(PE_REQUIRED) && PE_CONFIRM.iter().any(|m| pe.has(m))
    }
}

impl Engine for BishopEngine {
    fn id(&self) -> &'static str {
        "bishop"
    }

    fn name(&self) -> &'static str {
        "BISHOP"
    }

    fn description(&self) -> String {
        tr!(
            "BISHOP 引擎（BSArc 封包 / BSG 与分层图像 / BSXScript 3.3 脚本与译文 / CG 鉴赏 / 存档）",
            "BISHOP engine (BSArc archives / BSG & layered images / BSXScript 3.3 scripts & text / CG gallery / saves)"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        Self::matches_pe(pe)
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        // 1. 优先检查 bsxx.dat（支持明文与整文件 XOR 0xFF 混淆）
        let bsxx = dir.join("bsxx.dat");
        if bsxx.is_file() {
            let mut head = [0u8; 16];
            if let Ok(mut f) = std::fs::File::open(&bsxx)
                && std::io::Read::read_exact(&mut f, &mut head).is_ok()
                && let Some(obf) = bsx::probe_head(&head)
            {
                let note = if obf { tr!("（XOR 0xFF 混淆）", " (XOR 0xFF)") } else { "" };
                return Ok(Some(trf!("BISHOP 脚本 bsxx.dat{note}", "BISHOP script bsxx.dat{note}")));
            }
        }

        // 2. 扫描根目录的 .bsa / .mod 封包头
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::from(e).context(dir.display().to_string())),
        };
        let mut names: Vec<_> = rd.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let p = entry.path();
            if p.is_file()
                && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bsa") || x.eq_ignore_ascii_case("mod"))
                && let Some((ver, _)) = bsa::probe_file(&p)?
            {
                let rel = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                return Ok(Some(trf!("BISHOP 封包 {rel}（{}）", "BISHOP archive {rel} ({})", ver.label())));
            }
        }
        Ok(None)
    }

    fn subdirs(&self) -> &'static [&'static str] {
        &["bgm", "bgs", "movie", "graphics", "voice", "se", "define", "save", "cache"]
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(BishopGame::open(root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(BishopGame::open_task(root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".bsa", ".mod", "head(\"BSArc\\0\\0\\0\")"],
            audio: vec![".ogg", "head(\"OggS\")"],
            image: vec![".bsg", "head(\"BSS-Graphics\\0\\0\\0\\0\")", "head(\"BSS-Composition\\0\")", ".bmp", ".png"],
            script: vec!["bsxx.dat", "head(\"BSXScript 3.3\")", ".cfg", ".ini", "cg.dat", "scene.dat", ".db", ".layout"],
            video: vec![".mpg", "<ffmpeg>"],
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
        assert!(doc.contains(vnab_core::engine::support_section(&BishopEngine).trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn layout_evidence_detects_bsa_and_bsxx() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(BishopEngine.layout_evidence(&tmp).unwrap().is_none());

        // 非 BISHOP 封包不匹配
        std::fs::write(tmp.join("fake.bsa"), b"NOTBSA00\x03\x00\x00\x00\x10\x00\x00\x00").unwrap();
        assert!(BishopEngine.layout_evidence(&tmp).unwrap().is_none());

        // 写入合法 BSArc v3 封包后匹配
        bsa::pack(&tmp.join("define.bsa"), bsa::Version::V3, &[("a.txt", b"ok")]).unwrap();
        assert!(BishopEngine.layout_evidence(&tmp).unwrap().is_some());

        // 写入混淆版 bsxx.dat 也匹配
        std::fs::remove_file(tmp.join("define.bsa")).unwrap();
        let script = bsx::build_synthetic_script(&["L00"], &[], &["hi"]);
        let obf: Vec<u8> = script.iter().map(|&b| !b).collect();
        std::fs::write(tmp.join("bsxx.dat"), obf).unwrap();
        let ev = BishopEngine.layout_evidence(&tmp).unwrap().unwrap();
        assert!(ev.contains("bsxx.dat"));
        assert!(vnab_core::engine::by_id("bishop").is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
