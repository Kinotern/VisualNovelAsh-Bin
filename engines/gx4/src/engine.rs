//! 引擎注册：识别 + 打开 + 支持表 + 命令行。

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::game::Gx4Game;

/// GX4 / NeXAS 引擎插件实例。
pub struct Gx4Engine;

register_engine!(Gx4Engine);

/// PE 里必含的封包魔术（写盘工具与读取端共用）。
const PE_REQUIRED: &[u8] = b"PAC VER-1.00";
/// 辅助确认：引擎自己的类名 / SPM 魔术。
const PE_CONFIRM: [&[u8]; 3] = [b"SPM VER-", b"AliceAssetPackageManager", b"GX4_AssetPackageManager"];

impl Gx4Engine {
    /// PE 是否属于本引擎（不硬编码任何游戏名）。
    #[must_use]
    pub fn matches_pe(pe: &PeImage) -> bool {
        pe.has(PE_REQUIRED) && PE_CONFIRM.iter().any(|m| pe.has(m))
    }
}

/// 读文件头 16 字节（短文件返回实际字节数）。
fn head16(path: &Path) -> Option<[u8; 16]> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 16];
    let n = f.read(&mut buf).ok()?;
    (n == 16).then_some(buf)
}

impl Engine for Gx4Engine {
    fn id(&self) -> &'static str {
        "gx4"
    }

    fn name(&self) -> &'static str {
        "GX4 / NeXAS"
    }

    fn description(&self) -> String {
        tr!(
            "GX4 / NeXAS 引擎（PAC 封包 / QuickLZ 立绘包 / UnityFS 资产束贴图与语音 / SPM 图集元数据）",
            "GX4 / NeXAS engine (PAC archives / QuickLZ sprite packs / UnityFS textures & voices / SPM atlas metadata)"
        )
        .to_owned()
    }

    fn pe_evidence(&self, pe: &PeImage) -> bool {
        Self::matches_pe(pe)
    }

    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::from(e).context(dir.display().to_string())),
        };
        let mut names: Vec<_> = rd.flatten().collect();
        names.sort_by_key(std::fs::DirEntry::file_name);
        let mut pacs = Vec::new();
        for entry in names {
            let p = entry.path();
            if !p.is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac")) {
                continue;
            }
            if head16(&p).is_some_and(|h| crate::pac::probe_head(&h)) {
                pacs.push(p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()));
            }
        }
        if pacs.is_empty() {
            return Ok(None);
        }
        let update = if dir.join("Update").is_dir() { tr!("，含 Update 覆盖包", ", with Update overlay") } else { "" };
        Ok(Some(trf!(
            "GX4 封包 {}（{}{}）",
            "GX4 archives {} ({}{})",
            pacs.join("、"),
            pacs.len(),
            update
        )))
    }

    fn subdirs(&self) -> &'static [&'static str] {
        &["update", "movie", "aonatsu_line_data", "game_data", "data"]
    }

    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(Gx4Game::open(root)?))
    }

    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(Gx4Game::open_task(root, task)?))
    }

    fn support(&self) -> Support {
        Support {
            archive: vec![".pac", "head(\"PAC VER-1.00\")", "Update/*Update*.pac", "movie/*.dat"],
            audio: vec![tr!("AudioClip: Vorbis (FSB5, 束内资源)", "AudioClip: Vorbis (FSB5, bundled resource)")],
            image: vec!["Texture2D: RGBA32 / RGB24 / ARGB32 / BC1 / BC3 / BC7", tr!("Sprite（随束同名的 Texture2D）", "Sprite (Texture2D with matching bundle name)")],
            script: vec!["SPM VER-2.00", "SPM VER-2.02"],
            video: vec![tr!("VideoClip: mp4 (束内 .resource)", "VideoClip: mp4 (bundled .resource)")],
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
        if !path.is_file() { return; }
        let doc = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let zh = vnab_core::i18n::with_zh(true, || vnab_core::engine::support_section(&Gx4Engine));
        let en = vnab_core::i18n::with_zh(false, || vnab_core::engine::support_section(&Gx4Engine));
        assert!(doc.contains(zh.trim_end()) || doc.contains(en.trim_end()), "vnab support 支持表未同步");
    }

    #[test]
    fn layout_evidence_needs_a_real_pac() {
        let tmp = std::env::temp_dir().join(format!("vnab_gx4_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(Gx4Engine.layout_evidence(&tmp).unwrap().is_none());

        // 假 pac：魔术对但条目链不成立 —— 只做头判定，所以算命中
        std::fs::write(tmp.join("Visual.pac"), b"PAC VER-1.00\0\0\0\0rest").unwrap();
        assert!(Gx4Engine.layout_evidence(&tmp).unwrap().is_some());

        // 不是 pac 的扩展名不参与
        std::fs::remove_file(tmp.join("Visual.pac")).unwrap();
        std::fs::write(tmp.join("Visual.bin"), b"PAC VER-1.00\0\0\0\0").unwrap();
        assert!(Gx4Engine.layout_evidence(&tmp).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn registered() {
        assert!(vnab_core::engine::by_id("gx4").is_some());
    }
}
