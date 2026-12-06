//! BGI / Ethornell 脚本静态指令表（纯 Rust `const` 映射，无外部 JSON 依赖）：
//! - 编译脚本 v1（`BurikoCompiledScriptVer1.00`）核心指令与官方系统调用名（`0x000..0x600`）
//! - 紧凑虚拟机 `._bp` 指令立即数布局与核心指令名（对照 `ona.exe` / `vnlens` `0x1401CFB80`）

use std::collections::HashMap;
use std::sync::OnceLock;

use vnab_core::ir::{ArgName, BasicOperation, ControlFlowOperation, DataOperation, Operation, Qualifier, StorageOperation};

/// v1 指令操作数格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V1Args {
    None,
    I32,
    U32,
    Offset,
    String,
    /// `0x07B`: `(u32, i32, i32)`
    Triple,
    /// `0x07E`: 部分引擎为代码偏移，部分引擎为函数名字符串偏移
    F07e,
    /// `0x07F`: `line("file", line_no)` -> `(u32 str_off, i32 line)`
    Line,
}

impl V1Args {
    #[must_use]
    pub const fn byte_len(self) -> usize {
        match self {
            Self::None => 0,
            Self::I32 | Self::U32 | Self::Offset | Self::String | Self::F07e => 4,
            Self::Line => 8,
            Self::Triple => 12,
        }
    }
}

/// 返回 v1 指令 `(操作数类型, 默认助记符)`。
#[must_use]
pub fn v1_spec(op: u32) -> Option<(V1Args, &'static str)> {
    if op >= 0x600 {
        return None;
    }
    let args = match op {
        0x000 | 0x002 | 0x004..=0x00F | 0x012..=0x017 | 0x03F => V1Args::I32,
        0x001 => V1Args::Offset,
        0x003 => V1Args::String,
        0x019 => V1Args::U32,
        0x07B => V1Args::Triple,
        0x07E => V1Args::F07e,
        0x07F => V1Args::Line,
        _ => V1Args::None,
    };
    Some((args, v1_name(op)))
}

/// v1 助记符（优先使用官方系统调用名，未命名的返回 `""` 由格式化器写 `f_xxx` / `sys_::f_xxx` 等）。
#[must_use]
pub fn v1_name(op: u32) -> &'static str {
    match op {
        0x000 => "push_dword",
        0x001 => "push_offset",
        0x002 => "push_base_offset",
        0x003 => "push_string",
        0x008 => "load",
        0x009 => "move",
        0x00A => "move_arg",
        0x010 => "load_base",
        0x011 => "store_base",
        0x018 => "jmp",
        0x019 => "jc",
        0x01A => "call",
        0x01B => "ret",
        0x01E => "reg_exception_handler",
        0x01F => "unreg_exception_handler",
        0x020 => "add",
        0x021 => "sub",
        0x022 => "mul",
        0x023 => "div",
        0x024 => "mod",
        0x025 => "and",
        0x026 => "or",
        0x027 => "xor",
        0x028 => "not",
        0x029 => "shl",
        0x02A => "shr",
        0x02B => "sar",
        0x030 => "eq",
        0x031 => "neq",
        0x032 => "leq",
        0x033 => "geq",
        0x034 => "lt",
        0x035 => "gt",
        0x038 => "bool_and",
        0x039 => "bool_or",
        0x03A => "bool_zero",
        0x03F => "nargs",
        0x07F => "line",
        // 官方系统调用映射（0x080..0x4B8）
        0x080 => "f_CopyMemory",
        0x081 => "f_ClearMemory",
        0x082 => "f_FillMemory",
        0x083 => "f_CompareMemory",
        0x090 => "f_CopyStrings",
        0x091 => "f_MergeStrings",
        0x092 => "f_ChangeToLowercase",
        0x093 => "f_SubstituteStringsBForStringsA",
        0x094 => "f_GetLengthOfStrings",
        0x095 => "f_CompareStrings",
        0x098 => "f_GenerateStringsFromNumber",
        0x099 => "f_GetStringsPartially",
        0x0A0 => "f_GetRandomNumber",
        0x0A8 => "f_ConvertStringsToNumber",
        0x0AA => "f_ConvertBooleanToNumber",
        0x0AC => "f_ConvertXNRToNumber",
        0x0C0 => "f_OutputDebugLog",
        0x0D0 => "f_JumpScriptEx",
        0x0E0 => "f_StoreValueToLocalWork",
        0x0E1 => "f_LoadValueFromLocalWork",
        0x0E2 => "f_StoreValueToGlobalWork",
        0x0E3 => "f_LoadValueFromGlobalWork",
        0x0E4 => "f_SetLocalFlag",
        0x0E5 => "f_GetLocalFlag",
        0x0E6 => "f_SetGlobalFlag",
        0x0E7 => "f_GetGlobalFlag",
        0x0E8 => "f_GetPointerToLocalStrings",
        0x0EA => "f_GetPointerToLocalShortStrings",
        0x0EB => "f_SetLocalShortStrings",
        0x0EC => "f_GetRegisteredStrings",
        0x0F0 => "f_CallScript",
        0x0F1 => "f_CallScenario",
        0x0F3 => "f_JumpScript",
        0x0F4 => "f_TerminateExecutionOfScript",
        0x0F5 => "f_SetEndOfScene",
        0x0F6 => "f_RegisterLabel",
        0x0F7 => "f_IsRegisteredLabel",
        0x0F8 => "f_DisplayNumber",
        0x0F9 => "f_DisplayStrings",
        0x0FA => "f_DumpMemory",
        0x0FB => "f_NotifyOfFunctionName",
        0x0FC => "f_SelectCompiledScriptFile",
        0x0FD => "f_SetDebugString",
        0x0FE => "f_NotifyOfLineCount",
        0x0FF => "f_DisplayIP",
        0x100 => "f_GetTime",
        0x101 => "f_GetTickCount",
        0x102 => "f_GetPositionOfMouseCursor",
        0x107 => "f_IsDefaultName",
        0x108 => "f_SetSubstitutionName",
        0x109 => "f_SetDefaultName",
        0x10A => "f_CallInputNameWindow",
        0x10B => "f_SetName",
        0x10E => "f_ExecuteSaving",
        0x10F => "f_LinkToSite",
        0x110 => "f_Wait",
        0x111 => "f_WaitForInput",
        0x112 => "f_InitializeTiming",
        0x113 => "f_WaitForTiming",
        0x118 => "f_SetSceneName",
        0x119 => "f_CancelSkipping",
        0x11A => "f_SetSceneInformation",
        0x11B => "f_SetDate",
        0x11C => "f_SetComment",
        0x11E => "f_SetCaption",
        0x11F => "f_SetEndOfDay",
        0x13F => "f_SetDefaultCaption",
        0x140 => "f_PrintMessage",
        0x141 => "f_ClearMessage",
        0x142 => "f_StartNewLine",
        0x143 => "f_RegisterTextToHistory",
        0x144 => "f_DontRegisterTextToHistory",
        0x145 => "f_SetTextSpeed",
        0x148 => "f_DontClearName",
        0x149 => "f_SetClearName",
        0x14A => "f_SetNameDecoration",
        0x150 => "f_EnableWindow",
        0x151 => "f_DisableWindow",
        0x160 => "f_Select",
        0x164 => "f_InitializeSelectedItem",
        0x165 => "f_EnableItem",
        0x166 => "f_DisableItem",
        0x168 => "f_SelectIcon",
        0x169 => "f_SelectIconEx",
        0x16A => "f_SelectRTC",
        0x16B => "f_SelectRTCMap",
        0x17C => "f_SelectColorSx",
        0x17E => "f_SelectDateSpot",
        0x17F => "f_SelectMap",
        0x180 => "f_PlayBGM",
        0x181 => "f_PlayDividedBGM",
        0x184 => "f_StopBGM",
        0x185 => "f_FadeOutBGM",
        0x186 => "f_ChangeVolumeOfBGM",
        0x187 => "f_PauseBGM",
        0x188 => "f_SetMusicTelop",
        0x190 => "f_PlayStreamingSE",
        0x194 => "f_StopStreamingSE",
        0x195 => "f_FadeOutStreamingSE",
        0x198 => "f_PlayStreamingVoice",
        0x19C => "f_StopStreamingVoice",
        0x1A0 => "f_PlaySE",
        0x1A1 => "f_PlaySESx",
        0x1A2 => "f_StopSE",
        0x1A3 => "f_FadeOutSE",
        0x1A4 => "f_WaitToFinishSEPlaying",
        0x1A8 => "f_PlayVoice",
        0x1A9 => "f_PlayVoiceSx",
        0x1AA => "f_StopVoice",
        0x1AB => "f_FadeOutVoice",
        0x1AC => "f_WaitToFinishVoicePlaying",
        0x1BF => "f_PlayMovie",
        0x220 => "f_PreloadBitmap",
        0x240 => "f_DrawBG",
        0x241 => "f_DrawBGWithMask",
        0x242 => "f_DrawBGEx",
        0x244 => "f_FadeBG",
        0x245 => "f_FadeBGWithMask",
        0x280 => "f_DrawScene",
        0x281 => "f_DrawSceneWithMask",
        0x284 => "f_ChangeScene",
        0x288 => "f_FadeScene",
        0x289 => "f_FadeSceneWithMask",
        0x2C0 => "f_DrawBustshot",
        0x2C1 => "f_DrawBustshotEx",
        0x2C2 => "f_MoveBustshot",
        0x2C3 => "f_MoveBustshotEx",
        0x2C6 => "f_ChangeBustshot",
        0x2C7 => "f_ChangeBustshotEx",
        0x2C8 => "f_FadeBustshot",
        0x2D0 => "f_DrawFace",
        0x2D2 => "f_FadeFace",
        0x300 => "f_DrawSprite",
        0x301 => "f_DrawSpriteEx",
        0x306 => "f_FadeSprite",
        0x380 => "f_DrawFilm",
        0x388 => "f_FadeFilm",
        0x390 => "f_Blackout",
        0x391 => "f_Whiteout",
        0x3F0 => "f_ShakeScreen",
        0x400 => "f_SetNumberOfThumbnailOfCG",
        0x401 => "f_SetNumberOfThumbnailOfReplay",
        0x402 => "f_SetInformationOfThumbnailOfCG",
        0x403 => "f_SetInformationOfThumbnailOfReplay",
        0x404 => "f_SetInformationOfMusic",
        0x421 => "f_SetCharacterInformationOfBustshot",
        0x422 => "f_SetPoseInformationOfBustshot",
        0x423 => "f_SetClothesInformationOfBustshot",
        0x424 => "f_SetSizeInformationOfBustshot",
        0x425 => "f_SetFaceInformationOfBustshot",
        0x460 => "f_SelectLine",
        0x4B0 => "f_SetUpdateCheckURL",
        _ => "",
    }
}

/// 格式化任意 v1 操作码的显示名（有名用名，无名按区间写成 `f_xxx` / `sys_::f_xxx` / `msg_::f_xxx` / `slct::f_xxx` / `snd_::f_xxx` / `grp_::f_xxx`）。
#[must_use]
pub fn format_v1_name(op: u32) -> String {
    let known = v1_name(op);
    if !known.is_empty() {
        return known.to_owned();
    }
    match op {
        0x000..0x100 => format!("f_{op:03x}"),
        0x100..0x140 => format!("sys_::f_{op:03x}"),
        0x140..0x160 => format!("msg_::f_{op:03x}"),
        0x160..0x180 => format!("slct::f_{op:03x}"),
        0x180..0x200 => format!("snd_::f_{op:03x}"),
        0x200..0x400 => format!("grp_::f_{op:03x}"),
        _ => format!("usr_::f_{op:03x}"),
    }
}

static V1_NAME_MAP: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();

/// 将 v1 反汇编指令名解析回操作码号（同时接受官方名和 `f_xxx` / `前缀::f_xxx` 原始名）。
#[must_use]
pub fn parse_v1_name(name: &str) -> Option<u32> {
    let bare = name.rsplit("::").next().unwrap_or(name);
    if let Some(hex) = bare.strip_prefix("f_")
        && hex.len() == 3
        && let Ok(op) = u32::from_str_radix(hex, 16)
        && op < 0x600
    {
        return Some(op);
    }
    let map = V1_NAME_MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for op in 0..0x600u32 {
            let s = v1_name(op);
            if !s.is_empty() {
                m.entry(s).or_insert(op);
            }
        }
        m
    });
    map.get(bare).copied()
}

/// 判断 v1 操作码是否为选项类系统调用。
#[must_use]
pub const fn is_v1_select(op: u32) -> bool {
    matches!(op, 0x160 | 0x168 | 0x169 | 0x16A | 0x16B | 0x17C | 0x17E | 0x17F | 0x460)
}

/// 算术 / 比较指令到 `vnab_core::ir` 的映射（编译脚本与紧凑虚拟机共用同一套编码）。
#[must_use]
pub fn ir_arithmetic(code: u32) -> Option<(Operation, Option<Qualifier>)> {
    Some(match code {
        0x20 => (Operation::Basic(BasicOperation::Add), None),
        0x21 => (Operation::Basic(BasicOperation::Subtract), None),
        0x22 => (Operation::Basic(BasicOperation::Multiply), None),
        0x23 => (Operation::Basic(BasicOperation::Divide), None),
        0x24 => (Operation::Basic(BasicOperation::Remainder), None),
        0x25 => (Operation::Basic(BasicOperation::BitAnd), None),
        0x26 => (Operation::Basic(BasicOperation::BitOr), None),
        0x27 => (Operation::Basic(BasicOperation::BitXor), None),
        0x28 => (Operation::Basic(BasicOperation::BitNot), None),
        0x29 => (Operation::Basic(BasicOperation::ShiftLeft), None),
        0x2A => (Operation::Basic(BasicOperation::ShiftRight), Some(Qualifier::Logical)),
        0x2B => (Operation::Basic(BasicOperation::ShiftRight), Some(Qualifier::Arithmetic)),
        0x30 => (Operation::ControlFlow(ControlFlowOperation::Equal), None),
        0x31 => (Operation::ControlFlow(ControlFlowOperation::NotEqual), None),
        0x32 => (Operation::ControlFlow(ControlFlowOperation::LessEqual), None),
        0x33 => (Operation::ControlFlow(ControlFlowOperation::GreaterEqual), None),
        0x34 => (Operation::ControlFlow(ControlFlowOperation::Less), None),
        0x35 => (Operation::ControlFlow(ControlFlowOperation::Greater), None),
        0x38 => (Operation::ControlFlow(ControlFlowOperation::LogicalAnd), None),
        0x39 => (Operation::ControlFlow(ControlFlowOperation::LogicalOr), None),
        0x3A => (Operation::ControlFlow(ControlFlowOperation::LogicalNot), None),
        _ => return None,
    })
}

/// 编译脚本 v1 操作码到 IR 语义的映射。
#[must_use]
pub fn ir_compiled(code: u32) -> (Operation, Option<Qualifier>) {
    match code {
        0 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::Integer)),
        1 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::CodeAddress)),
        2 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::LocalAddress)),
        3 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::Text)),
        8 => (Operation::Storage(StorageOperation::Load), None),
        9 => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Checked)),
        10 => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Unchecked)),
        0x10 => (Operation::Storage(StorageOperation::GetStackPointer), None),
        0x11 => (Operation::Storage(StorageOperation::SetStackPointer), None),
        0x15 | 0x16 | 0x18 => (Operation::ControlFlow(ControlFlowOperation::Jump), None),
        0x17 | 0x19 => (Operation::ControlFlow(ControlFlowOperation::Branch), None),
        0x1A => (Operation::ControlFlow(ControlFlowOperation::Call), None),
        0x1B => (Operation::ControlFlow(ControlFlowOperation::Return), None),
        0x1E => (Operation::ControlFlow(ControlFlowOperation::RegisterException), None),
        0x1F => (Operation::ControlFlow(ControlFlowOperation::UnregisterException), None),
        0x3F => (Operation::Storage(StorageOperation::GetArguments), None),
        0x7F => (Operation::Data(DataOperation::SourceLocation), None),
        0xF4 => (Operation::ControlFlow(ControlFlowOperation::Halt), None),
        _ => ir_arithmetic(code).unwrap_or((Operation::Unknown, None)),
    }
}

#[must_use]
pub fn ir_compiled_arg(code: u32, index: usize) -> ArgName {
    match (code, index) {
        (0, 0) => ArgName::Value,
        (1, 0) => ArgName::Target,
        (2, 0) => ArgName::LocalOffset,
        (3, 0) => ArgName::Text,
        (8..=10, 0) => ArgName::Mode,
        (0x17 | 0x19, 0) => ArgName::Condition,
        (0x3F, 0) => ArgName::Count,
        (0x7F, 0) => ArgName::SourceFile,
        (0x7F, 1) => ArgName::SourceLine,
        _ => ArgName::Unknown(index as u64),
    }
}

/// 紧凑虚拟机（`._bp`）立即数编码种类（对照运行时 `0x1401CFB80`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BpEnc {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    I64,
    Signed,
    Tagged,
}

/// 紧凑虚拟机单字节操作码立即数表（不含变长 `0x03/0x0B/0x15/0xE2/0xE3` 与双字节扩展前缀）。
#[must_use]
pub fn bp_layout(code: u8) -> Option<&'static [BpEnc]> {
    use BpEnc::*;
    Some(match code {
        0x00 | 0x3C => &[I8],
        0x01 | 0x05 | 0x06 | 0x13 | 0xEE => &[I16],
        0x02 => &[I32],
        0x04 | 0x0F | 0x19 | 0x1D | 0x1E | 0xD4 | 0xE8 => &[U16],
        0x08 | 0x09 | 0x0A | 0x3E => &[U8],
        0x0C => &[U8, U8],
        0x0D | 0x1F => &[Tagged],
        0x0E | 0xD6 | 0xE4..=0xE7 => &[U16, Tagged],
        0x10
        | 0x11
        | 0x14
        | 0x16
        | 0x17
        | 0x20..=0x2B
        | 0x30..=0x35
        | 0x38..=0x3A
        | 0x40
        | 0x42..=0x49
        | 0x50..=0x5B
        | 0x5D..=0x71
        | 0x73..=0x75
        | 0x77..=0x7E => &[],
        0x12 | 0x2C..=0x2F | 0xEC => &[Signed],
        0x18 | 0xEF => &[U32],
        0x1A | 0x1B | 0xD5 | 0xD8 | 0xED => &[U16, Signed],
        0x1C => &[U16, I8],
        0x36 | 0x3F => &[U8, Signed],
        0x37 => &[U8, I16, Signed],
        0x3B => &[U8, I16],
        0xD7 => &[U16, U16, Tagged],
        0xDA => &[U8, U16, Signed],
        0xDB => &[U8, U16, Tagged, Signed],
        0xDC => &[U8, I16, U16, Signed],
        0xDD => &[U8, I16, U16, Tagged, Signed],
        0xDE => &[I16, U16],
        0xDF => &[I16, U16, Tagged],
        0xE9 => &[U16, U16],
        0xEA | 0xF1 => &[U16, U16, Signed],
        0xF0 => &[U32, U16, Signed],
        0xF2 => &[U16, U16, U16, Signed],
        0xF4 => &[U16, I32, U16, I16],
        0xF5 => &[U16, U16, I16, U16, I16],
        0xF7 | 0xFB => &[U16, U16, I16],
        0xF8 => &[I32, U16, I16],
        0xF9 => &[U16, I16, U16, I16],
        0xFA => &[U32, U16, I16],
        _ => return None,
    })
}

/// 紧凑虚拟机核心操作码名（便于浏览器预览阅读）。
#[must_use]
pub fn bp_name(opcode: u32) -> &'static str {
    match opcode {
        0x00 => "push_byte",
        0x01 => "push_word",
        0x02 => "push_dword",
        0x03 => "pushx",
        0x04 => "push_base_offset",
        0x05 => "push_string",
        0x06 => "push_offset",
        0x08 => "load",
        0x09 => "move",
        0x0A => "store_ptr",
        0x0B => "store_bytes",
        0x0C => "store_many",
        0x0D => "store_imm",
        0x0E => "store_base_imm",
        0x0F => "store_base_typed",
        0x10 => "load_base",
        0x11 => "store_base",
        0x12 => "add_frame",
        0x13 => "jump_rel16",
        0x14 => "jmp",
        0x15 => "jc",
        0x16 => "call",
        0x17 => "ret",
        0x20 => "add",
        0x21 => "sub",
        0x22 => "mul",
        0x23 => "div",
        0x24 => "mod",
        0x25 => "and",
        0x26 => "or",
        0x27 => "xor",
        0x28 => "not",
        0x29 => "shl",
        0x2A => "shr",
        0x2B => "sar",
        0x30 => "eq",
        0x31 => "neq",
        0x32 => "leq",
        0x33 => "geq",
        0x34 => "lt",
        0x35 => "gt",
        0x38 => "bool_and",
        0x39 => "bool_or",
        0x3A => "bool_zero",
        0xEE => "call_rel16",
        0x8162 => "sys2_set_binary_display_mode",
        0x8163 => "sys2_set_display_mode",
        0x8164 => "sys2_apply_display_size",
        0x9006 => "grp1_current_surface_size_set",
        _ => "",
    }
}

/// 紧凑虚拟机双字节扩展操作码前缀表。
pub const BP_EXT_PREFIXES: &[u8] = &[0x7F, 0x80, 0x81, 0x90, 0x91, 0x92, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xFF];

static BP_NAME_MAP: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();

/// 将 `._bp` 反汇编指令名解析回操作码号（同时接受官方名、`op_XX` 和 `ext_XX_YY`）。
#[must_use]
pub fn parse_bp_name(name: &str) -> Option<u32> {
    if let Some(hex) = name.strip_prefix("op_")
        && hex.len() == 2
        && let Ok(op) = u8::from_str_radix(hex, 16)
    {
        return Some(u32::from(op));
    }
    if let Some(rest) = name.strip_prefix("ext_")
        && let Some((hi_s, lo_s)) = rest.split_once('_')
        && hi_s.len() == 2
        && lo_s.len() == 2
        && let (Ok(hi), Ok(lo)) = (u8::from_str_radix(hi_s, 16), u8::from_str_radix(lo_s, 16))
        && BP_EXT_PREFIXES.contains(&hi)
    {
        return Some((u32::from(hi) << 8) | u32::from(lo));
    }
    let map = BP_NAME_MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for op in 0..=0xFFu32 {
            let s = bp_name(op);
            if !s.is_empty() {
                m.entry(s).or_insert(op);
            }
        }
        for &hi in BP_EXT_PREFIXES {
            for lo in 0..=0xFFu32 {
                let op = (u32::from(hi) << 8) | lo;
                let s = bp_name(op);
                if !s.is_empty() {
                    m.entry(s).or_insert(op);
                }
            }
        }
        m
    });
    map.get(name).copied()
}

/// 紧凑虚拟机操作码到 IR 语义的映射。
#[must_use]
pub fn ir_compact(code: u8) -> (Operation, Option<Qualifier>) {
    match code {
        0x00..=0x02 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::Integer)),
        0x03 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::Integers)),
        0x04 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::LocalAddress)),
        0x05 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::DataAddress)),
        0x06 => (Operation::Storage(StorageOperation::Push), Some(Qualifier::CodeAddress)),
        0x08 => (Operation::Storage(StorageOperation::Load), None),
        0x09 => (Operation::Storage(StorageOperation::Store), Some(Qualifier::AddressValue)),
        0x0A => (Operation::Storage(StorageOperation::Store), Some(Qualifier::ValueAddress)),
        0x0B => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Bytes)),
        0x0C => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Many)),
        0x0D => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Immediate)),
        0x0E => (Operation::Storage(StorageOperation::Store), Some(Qualifier::LocalImmediate)),
        0x0F => (Operation::Storage(StorageOperation::Store), Some(Qualifier::Local)),
        0x10 => (Operation::Storage(StorageOperation::GetStackPointer), None),
        0x11 => (Operation::Storage(StorageOperation::SetStackPointer), None),
        0x12 => (Operation::Storage(StorageOperation::AdjustStackPointer), None),
        0x13 | 0x14 => (Operation::ControlFlow(ControlFlowOperation::Jump), None),
        0x15 => (Operation::ControlFlow(ControlFlowOperation::Branch), None),
        0x16 | 0xEE => (Operation::ControlFlow(ControlFlowOperation::Call), None),
        0x17 => (Operation::ControlFlow(ControlFlowOperation::Return), None),
        _ => ir_arithmetic(u32::from(code)).unwrap_or((Operation::Unknown, None)),
    }
}
