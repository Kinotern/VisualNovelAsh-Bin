//! 根据已加载插件生成的格式支持表。

use vnab_core::engine;

/// 按引擎 ID 排序生成各引擎的 Markdown 支持表。
#[must_use]
pub fn markdown() -> String {
    let mut s = String::from(concat!(
        "# 支持格式\n\n",
        "本表由 `vnab support` 按装着的引擎插件生成，测试会核对它与插件一致。\n",
        "有扩展名的格式写 `.ext`；按文件头判断的写 `head(\"...\")`（ASCII）或 `hex(\"...\")`；",
        "FFmpeg 通用解码的视频容器写 `<ffmpeg>`；不支持填 `—`。\n",
        "各引擎的详细说明见 [engines/](engines/)，移植数据包见 [export.md](export.md)，脚本 IR 见 [script-ir.md](script-ir.md)。\n\n",
        "# 引擎\n",
    ));
    for e in engine::engines() {
        s.push_str(&engine::support_section(e));
    }
    s
}
