//! 游戏目录里的设置文件 `yscfg.dat`（引擎设置程序和引擎共用）和 `yssfs.dat`（存档放哪）。
//!
//! 都是 32 个 u32，引擎固定读 128 字节（555 版 exe 0x4666B0、0x4669E8）。各项的含义对照设置程序
//! （`エンジン設定.exe` 的对话框和 0x401168、0x401518、缺省值 0x401BA4）和引擎里用到它们的地方；
//! 两边都没有用的照编号写。文本形式是 TOML，读回逐字节相同。

use std::fmt::Write as _;

use anyhow::{Context, Result, ensure};

use crate::game::file_name;

/// 文件大小。
pub const SIZE: usize = 128;

/// 取值 → 说明（中、英）。
type Value = (u32, &'static str, &'static str);

/// 一项。
struct Field {
    index: usize,
    key: &'static str,
    title: (&'static str, &'static str),
    values: &'static [Value],
}

const OFF_ON: &[Value] = &[(0, "否", "no"), (1, "是", "yes")];

const fn field(index: usize, key: &'static str, zh: &'static str, en: &'static str, values: &'static [Value]) -> Field {
    Field { index, key, title: (zh, en), values }
}

/// `yscfg.dat` 配置字段表。
const CONFIG: &[Field] = &[
    field(0, "movie_directshow", "用 DirectShow 放影片", "play movies with DirectShow", OFF_ON),
    field(2, "sse", "能用 SSE 就用", "use SSE when available", OFF_ON),
    field(3, "sse2", "能用 SSE2 就用", "use SSE2 when available", OFF_ON),
    field(4, "multi_core", "能用多核就用", "use several cores when available", OFF_ON),
    field(
        6,
        "fullscreen_resolution",
        "全屏时的分辨率",
        "resolution in full screen",
        &[(0, "换成宽高比最合适的", "switch to the best aspect ratio"), (1, "不换", "keep")],
    ),
    field(
        7,
        "fullscreen_scaling",
        "全屏时的放大方式",
        "scaling in full screen",
        &[
            (0, "内接：保持宽高比，放到一边贴住屏幕", "fit inside, keeping the aspect ratio"),
            (1, "外接：保持宽高比，铺满屏幕，会裁掉一些", "cover the screen, keeping the aspect ratio (parts are cut off)"),
            (2, "拉伸：不管宽高比，铺满屏幕", "stretch to the screen"),
            (3, "不放大", "no scaling"),
        ],
    ),
    field(
        8,
        "renderer",
        "画面的绘制方式",
        "renderer",
        &[
            (0, "GPU 双三次（新版设置程序没有这项，按 1 处理）", "GPU bicubic (not offered by newer setting programs, treated as 1)"),
            (1, "GPU 双线性", "GPU bilinear"),
            (2, "CPU 双线性", "CPU bilinear"),
            (3, "CPU 最近邻", "CPU nearest neighbour"),
        ],
    ),
    field(
        9,
        "title_double_click",
        "双击标题栏",
        "double click on the title bar",
        &[(0, "窗口最大化", "maximise the window"), (1, "窗口恢复原始大小", "reset the window size")],
    ),
    field(
        10,
        "start_window",
        "启动时的窗口",
        "window at start",
        &[(0, "上次退出时的位置和大小", "as it was at the last exit"), (1, "屏幕中央、原始大小", "centred, normal size")],
    ),
    field(12, "software_vertex", "只用软件顶点处理（设置程序里没有）", "software vertex processing only (not in the setting program)", OFF_ON),
    field(
        13,
        "texture_16bit",
        "贴图的位数（设置程序里没有）",
        "texture depth (not in the setting program)",
        &[(0, "32 位 A8R8G8B8", "32 bit A8R8G8B8"), (1, "16 位 A4R4G4B4", "16 bit A4R4G4B4")],
    ),
    field(
        14,
        "texture_dither",
        "16 位贴图用误差扩散抖动（设置程序里没有）",
        "error-diffusion dithering for 16-bit textures (not in the setting program)",
        OFF_ON,
    ),
    field(22, "disable_aero", "运行时强制关掉 Aero", "turn Aero off while running", OFF_ON),
];

/// `yssfs.dat` 存档目录字段表。
const SAVE_FOLDER: &[Field] = &[field(
    21,
    "save_folder",
    "存档放哪",
    "where saves are kept",
    &[
        (0, "游戏目录的 save", "save in the game folder"),
        (1, "%APPDATA%\\<公司>_SaveData\\<游戏>\\save", "%APPDATA%\\<company>_SaveData\\<game>\\save"),
        (2, "我的文档\\<公司>_SaveData\\<游戏>\\save", "Documents\\<company>_SaveData\\<game>\\save"),
        (3, "我的文档\\My Games\\<公司>_SaveData\\<游戏>\\save", "Documents\\My Games\\<company>_SaveData\\<game>\\save"),
    ],
)];

/// 引擎里写死的两个文件名（0x83F4D4、0x83F4E0）。
pub const FILES: [&str; 2] = ["yscfg.dat", "yssfs.dat"];

fn fields(name: &str) -> Option<&'static [Field]> {
    let [config, folder] = FILES;
    if name.eq_ignore_ascii_case(config) {
        Some(CONFIG)
    } else if name.eq_ignore_ascii_case(folder) {
        Some(SAVE_FOLDER)
    } else {
        None
    }
}

/// 是不是这两个文件（引擎按名字读）。
pub fn is_config(path: &std::path::Path) -> bool {
    fields(&file_name(path)).is_some()
}

/// `yssfs.dat` 里存档放哪（第 21 个 u32，引擎只认 0–3）。
pub fn save_folder(bytes: &[u8]) -> Result<u32> {
    check(bytes)?;
    let v = crate::io::u32_at(bytes, 21 * 4).unwrap_or_default();
    save_folder_name(v).with_context(|| trf!("未知的存档位置 {v}", "unknown save folder {v}"))?;
    Ok(v)
}

/// 存档位置的说明。
pub fn save_folder_name(v: u32) -> Option<&'static str> {
    SAVE_FOLDER.first()?.values.iter().find(|x| x.0 == v).map(|x| tr!(x.1, x.2))
}

fn check(bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() == SIZE, "{}", trf!("应当是 {SIZE} 字节，实际 {}", "expected {SIZE} bytes, found {}", bytes.len()));
    Ok(())
}

fn key_of(list: &[Field], index: usize) -> String {
    list.iter().find(|f| f.index == index).map_or_else(|| format!("reserved_{index:02}"), |f| f.key.to_owned())
}

/// 可编辑的文本。
pub fn to_text(name: &str, bytes: &[u8]) -> Result<String> {
    let list = fields(name).context(tr!("不是引擎的设置文件", "not an engine configuration file"))?;
    check(bytes)?;
    let mut out = String::new();
    let (chunks, _) = bytes.as_chunks::<4>();
    for (i, c) in chunks.iter().enumerate() {
        let v = u32::from_le_bytes(*c);
        let key = key_of(list, i);
        if let Some(f) = list.iter().find(|f| f.index == i) {
            let choices: Vec<String> = f.values.iter().map(|(n, zh, en)| format!("{n} {}", tr!(*zh, *en))).collect();
            writeln!(out, "#! {}{}{}", tr!(f.title.0, f.title.1), tr!("：", ": "), choices.join(tr!("；", "; ")))?;
        }
        writeln!(out, "{key} = {v}")?;
    }
    Ok(out)
}

/// 文本 → 文件内容；32 项都要写。
pub fn from_text(name: &str, text: &str) -> Result<Vec<u8>> {
    let list = fields(name).context(tr!("不是引擎的设置文件", "not an engine configuration file"))?;
    let mut table: std::collections::BTreeMap<String, u32> = toml::from_str(text)?;
    let mut out = Vec::with_capacity(SIZE);
    for i in 0..SIZE / 4 {
        let key = key_of(list, i);
        let v = table.remove(&key).with_context(|| trf!("缺少 {key}", "{key} missing"))?;
        out.extend(v.to_le_bytes());
    }
    ensure!(table.is_empty(), "{}", trf!("未知项 {}", "unknown setting {}", table.into_keys().collect::<Vec<_>>().join(", ")));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn round_trips() {
        let b: Vec<u8> = (0..SIZE as u32 / 4).flat_map(|i| (i * 7).to_le_bytes()).collect();
        for name in ["yscfg.dat", "YSSFS.DAT"] {
            let t = to_text(name, &b).unwrap();
            assert_eq!(from_text(name, &t).unwrap(), b);
        }
        let t = to_text("yscfg.dat", &b).unwrap();
        assert!(t.contains("renderer = 56") && t.contains("reserved_31 = 217"), "{t}");
        assert!(from_text("yscfg.dat", &format!("{t}nothing = 1\n")).is_err() && from_text("yscfg.dat", &t.replace("sse = 14", "sse = -1")).is_err());
        // 少一项就报错，不当 0。
        assert!(from_text("yscfg.dat", &t.replace("renderer = 56\n", "")).is_err());
        assert!(to_text("yscfg.dat", &b[..100]).is_err() && to_text("a.dat", &b).is_err());
        assert!(is_config(Path::new("x/YSCFG.DAT")) && !is_config(Path::new("a.dat")));
        let mut b = vec![0u8; SIZE];
        b[84] = 3;
        assert_eq!(save_folder(&b).unwrap(), 3);
        b[84] = 4;
        assert!(save_folder(&b).is_err() && save_folder(&b[..127]).is_err());
    }

    #[test]
    #[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
    fn samples_round_trip() {
        for g in crate::samples::games() {
            for name in FILES {
                let Ok(b) = std::fs::read(g.join(name)) else { continue };
                assert_eq!(from_text(name, &to_text(name, &b).unwrap()).unwrap(), b, "{}", g.display());
                println!("{}\\{name}", g.display());
            }
        }
    }
}
