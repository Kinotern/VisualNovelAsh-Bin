//! `l2d`：Live2D 模型的命令（各引擎一样）。流程、文件的读写在 `vnab_model::live2d::work`，引擎只找出包、读字节、回封。
//!
//! | 命令 | 作用 | 输出（工作目录下） |
//! |---|---|---|
//! | `l2d export [封包…] [--only 成员]` | 包原样拆开；moc3、JSON 写成 TOML；写信息流 | `model\unpack`、`model\txt`、`model\flow` |
//! | `l2d import [封包…]` | 工作稿 `model\wk` 编回、重新打包并回封 | `model\out`、`archive\out` |
//! | `l2d info <成员>` | 一个包的概览：moc3 版本、各项个数、文件 | — |
//! | `l2d flow <成员> [--param 参数]` | 信息流：参数 → 部件 / 变形器 / 网格，物理、动作作用的参数 | `model\flow\<封包>\<成员>.toml` |

use clap::Subcommand;

#[derive(Subcommand, Debug, Clone)]
pub enum L2dCmd {
    /// Live2D 的包导出：原样拆到 <工作目录>\model\unpack，moc3、JSON 写成可改的 TOML 到 model\txt，信息流写到 model\flow
    Export {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 工作稿 <工作目录>\model\wk 里的 TOML 编回 moc3、JSON，重新打包写到 model\out，并回封到 archive\out（wk 里没有的先从 model\txt 复制）
    Import {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
    },
    /// 一个 Live2D 包的概览：moc3 版本、参数、部件、变形器、网格的个数，包里的文件
    Info {
        /// 成员名（虚拟路径或文件名，不分大小写）
        member: String,
        /// 在这个封包里找（默认是引擎实际用的那一份）
        #[arg(long, value_name = "封包")]
        arc: Option<String>,
    },
    /// 信息流：各参数驱动的部件、变形器、网格（直接和经由变形器），物理的输入输出、动作、表情作用的参数；写到 <工作目录>\model\flow\<封包>\<成员>.toml
    Flow {
        /// 成员名（虚拟路径或文件名，不分大小写）
        member: String,
        /// 在这个封包里找（默认是引擎实际用的那一份）
        #[arg(long, value_name = "封包")]
        arc: Option<String>,
        /// 只看这个参数，列出它影响的对象的名字
        #[arg(long, value_name = "参数名")]
        param: Option<String>,
    },
}

/// 命令说明的英文（并进 [`crate::cli`] 的公用对照表）。
pub const ENGLISH: &[(&str, &str)] = &[
    (
        "Live2D 的包导出：原样拆到 <工作目录>\\model\\unpack，moc3、JSON 写成可改的 TOML 到 model\\txt，信息流写到 model\\flow",
        "Export Live2D packages: files as they are to <work dir>\\model\\unpack, moc3 and JSON as editable TOML to model\\txt, the information flow to model\\flow",
    ),
    (
        "工作稿 <工作目录>\\model\\wk 里的 TOML 编回 moc3、JSON，重新打包写到 model\\out，并回封到 archive\\out（wk 里没有的先从 model\\txt 复制）",
        "Build the TOML in the working copy <work dir>\\model\\wk back into moc3 and JSON, repackage to model\\out and repack into archive\\out (files missing from wk are copied from model\\txt first)",
    ),
    (
        "一个 Live2D 包的概览：moc3 版本、参数、部件、变形器、网格的个数，包里的文件",
        "Overview of one Live2D package: moc3 version, numbers of parameters, parts, deformers, art meshes, files in the package",
    ),
    (
        "信息流：各参数驱动的部件、变形器、网格（直接和经由变形器），物理的输入输出、动作、表情作用的参数；写到 <工作目录>\\model\\flow\\<封包>\\<成员>.toml",
        "Information flow: the parts, deformers and art meshes each parameter drives (directly and through deformers), physics inputs and outputs, parameters set by motions and expressions; written to <work dir>\\model\\flow\\<archive>\\<member>.toml",
    ),
    ("只看这个参数，列出它影响的对象的名字", "Only this parameter, with the names of the objects it affects"),
    ("参数名", "PARAMETER"),
    ("封包名或封包文件，可多个；默认全部", "Archive names or archive files, several allowed; default all"),
    (
        "只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部",
        "Only this member (member name, case-insensitive; ending in / means a folder and every member under it), may be repeated; default all",
    ),
    ("成员名（虚拟路径或文件名，不分大小写）", "Member name (virtual path or file name, case-insensitive)"),
    ("在这个封包里找（默认是引擎实际用的那一份）", "Look in this archive (default: the copy the engine actually uses)"),
    ("Live2D 模型：导出成可改的 TOML、编回、概览、信息流", "Live2D models: export to editable TOML, build back, overview, information flow"),
];
