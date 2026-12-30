//! 脚本版本（`ysbin` 里各表头、脚本头的版本号）决定的东西。引擎只认自己那一个版本（`yst.ybn` 的版本不同就是错误 105000），
//! 表的字段、系统变量的编号都随版本固定，所以按版本号查，没有核实过的版本报错。
//!
//! | 依据 | 455 / 462 | 482 | 494 | 554 | 555 |
//! |---|---|---|---|---|---|
//! | 版本检查 | 105000 处比较的常量 | 0x45C2C2 | 同 | 同 | 0x463178 |
//! | `yst_list` 一项末尾的标志 | 没有（步长 20） | 有（24，0x45C5D1） | 有（24） | 有 | 0x463424 |
//! | `yscfg` 选项 | 6 个（标题长度在 64） | 9 个（76，0x45C8E8） | 9 个（76） | 9 个 | 0x463770 |
//! | 散文件优先策略 | 单文件外恒定先查散文件 | 同（0x40D712） | 同（0x40D706） | 按 `options[6..7]`（0x43FC5E） | 按 `options[6..7]`（0x4404D2） |
//! | `ysv` 的存储类 | 没有 | 有（0x450DD3） | 有 | 没有 | 0x451118 |
//! | 标签哈希 | CRC32 | MurmurHash2（0x45CD40） | MurmurHash2 | MurmurHash2 | MurmurHash2 |
//!
//! 系统变量的编号（形参、返回值、正文、字符表）取自各版本的变量表 `ysv.ybn` 和框架里用它们的脚本。

use anyhow::{Context, Result};

/// 一个版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub number: u32,
    /// `yst_list` 的每一项末尾有标志。
    pub list_flags: bool,
    /// `ysv` 的每个变量有存储类。
    pub storage: bool,
    /// `yscfg` 的选项个数。
    pub options: usize,
    /// 标签名的哈希是 MurmurHash2（否则 CRC32）。
    pub murmur: bool,
    /// 单文件模式以外是否恒定先查散文件（455/462 无开关；482/494 虽读入 9 个选项但未读取 `options[6..7]`；554/555 按 `options[6..7]` 决定）。
    loose_always: bool,
    /// 字符表：256 项的字符串数组（见 [`crate::chars`]）。
    pub chars: u16,
    /// 整数形参 `@PINT(n)`。
    pub pint: u16,
    /// 字符串形参 `$PSTR(n)`。
    pub pstr: u16,
    /// 字符串返回值 `$RSTR(n)`。
    pub rstr: u16,
    /// 正在显示的正文。
    pub text: [u16; 2],
}

const fn old(number: u32) -> Version {
    Version {
        number,
        list_flags: false,
        storage: false,
        options: 6,
        murmur: false,
        loose_always: true,
        chars: 92,
        pint: 50,
        pstr: 52,
        rstr: 56,
        text: [87, 88],
    }
}

const fn new(number: u32, loose_always: bool) -> Version {
    Version { number, list_flags: true, storage: true, options: 9, murmur: true, loose_always, chars: 127, pint: 53, pstr: 55, rstr: 62, text: [122, 123] }
}

/// 核实过的版本。
pub const ALL: [Version; 6] = [
    old(455),
    old(462),
    Version {
        number: 482,
        list_flags: true,
        storage: true,
        options: 9,
        murmur: true,
        loose_always: true,
        chars: 120,
        pint: 53,
        pstr: 55,
        rstr: 59,
        text: [115, 116],
    },
    new(494, true),
    Version {
        number: 554,
        list_flags: true,
        storage: false,
        options: 9,
        murmur: true,
        loose_always: false,
        chars: 117,
        pint: 50,
        pstr: 52,
        rstr: 56,
        text: [112, 113],
    },
    new(555, false),
];

impl Version {
    /// 474 的资源浏览不依赖完整脚本运行时表。
    pub(crate) const MEDIA_ONLY: u32 = 474;

    /// 474：0x456E0C 在偏移 76 读标题长度，之前有九个 32 位选项槽。
    pub(crate) fn config_options(number: u32) -> Result<usize> {
        match number {
            Self::MEDIA_ONLY => Ok(9),
            _ => Ok(Self::of(number)?.options),
        }
    }

    /// 按版本号；没有核实过的报错。
    pub fn of(number: u32) -> Result<&'static Version> {
        ALL.iter().find(|v| v.number == number).with_context(|| {
            let known: Vec<String> = ALL.iter().map(|v| v.number.to_string()).collect();
            trf!(
                "脚本版本 {number} 没有核实过，不支持（支持 {}）",
                "script version {number} has not been verified and is not supported (supported: {})",
                known.join(tr!("，", ", "))
            )
        })
    }

    /// The 474 list is independently known; its runtime profile is not.
    pub fn script_list_flags(number: u32) -> Result<bool> {
        match number {
            474 => Ok(true),
            _ => Ok(Self::of(number)?.list_flags),
        }
    }

    /// 未启用“散文件优先”开关的老版本（单文件模式以外恒定先找散文件：455 版 0x450449、462 版 0x451391、482 版 0x40D712、494 版 0x40D706）。
    pub fn loose_always(&self) -> bool {
        self.loose_always
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_versions_are_refused() {
        assert_eq!(Version::of(555).unwrap().chars, 127);
        assert_eq!((Version::of(482).unwrap().chars, Version::of(482).unwrap().rstr, Version::of(482).unwrap().text), (120, 59, [115, 116]));
        assert!(Version::of(455).unwrap().loose_always() && Version::of(482).unwrap().loose_always() && Version::of(494).unwrap().loose_always());
        assert!(!Version::of(554).unwrap().loose_always() && !Version::of(555).unwrap().loose_always());
        assert!(Version::of(300).is_err());
    }
}
