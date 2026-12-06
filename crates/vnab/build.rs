//! Windows：把程序图标（`../vnab-gui/assets/vnab.ico`）与 GPUI 所需应用清单（Common Controls v6 + PerMonitorV2 DPI）
//! 一并编进 `vnab.exe`。Explorer、任务栏以及按需加载的 `lib/vnab_gui.dll` 共用此图标与 SxS 激活上下文。

fn main() -> Result<(), String> {
    println!("cargo:rerun-if-changed=vnab.rc");
    println!("cargo:rerun-if-changed=../vnab-gui/assets/vnab.ico");
    println!("cargo:rerun-if-changed=../../third_party/gpui/resources/windows/gpui.manifest.xml");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("vnab.rc", embed_resource::NONE).manifest_required().map_err(|e| format!("无法嵌入程序资源：{e}"))?;
    }
    Ok(())
}
