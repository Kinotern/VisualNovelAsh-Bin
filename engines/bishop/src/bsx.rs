//! BISHOP `BSXScript 3.3` 脚本容器解析、线性反汇编、文本归类与保持字节码 MD5 不变的译文回封（`bsxx.dat`）。
//!
//! 二进制依据（原引擎 exe `sub_43C7A0` RVA `0x3C7A0`、`sub_43CDC0` RVA `0x3CDC0`、
//! `sub_40DCE0` RVA `0x0DCE0`、`sub_441FB0` / `sub_473240` RVA `0x73240`）：
//! - 支持整文件按位取反混淆（`XOR 0xFF`），回封时自动保持与原文件一致的混淆状态；
//! - 168 字节头（42 × `u32`）+ 系统变量绑定表（`hdr[10] × 8B`）+ 字节码段 + 7 张 UTF-16LE 表；
//! - `save/common.dat` 与 `save/no%03d` 仅校验字节码段 `[code_off .. code_off + code_size)` 的 MD5，
//!   故仅重建 Table 5（说话人）与 Table 6（正文/选项）可保证原版存档 100% 兼容；
//! - 完整支持指令集 `0x00..=0x41`、`U+E000..=U+E004`（`bsxx.ttf` 私有字形如爱心 ♥）与
//!   `U+E040..=U+E0FF`（合成浊点假名 `(ch + 0x5000) & 0xFFFF`）。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::browse::Row;

use crate::data::{md5_hex, push_utf16le_nul};

/// 明文魔数（16 字节）。
pub const BSX_MAGIC: &[u8; 16] = b"BSXScript 3.3\0\0\0";

/// 按位取反混淆后的魔数（16 字节）。
pub const BSX_MAGIC_INV: [u8; 16] = [!b'B', !b'S', !b'X', !b'S', !b'c', !b'r', !b'i', !b'p', !b't', !b' ', !b'3', !b'.', !b'3', 0xFF, 0xFF, 0xFF];

/// 判断前 16 字节是否为 `BSXScript 3.3`（返回 `Some(obfuscated)`）。
#[must_use]
pub fn probe_head(head: &[u8]) -> Option<bool> {
    if head.len() < 16 {
        return None;
    }
    if &head[0..16] == BSX_MAGIC {
        Some(false)
    } else if head[0..16] == BSX_MAGIC_INV {
        Some(true)
    } else {
        None
    }
}

/// 单个表描述符（`hdr[14 + t*4 .. +4]`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableDesc {
    pub idx_off: u32,
    pub idx_size: u32,
    pub pool_off: u32,
    pub pool_size: u32,
}

/// 系统变量绑定条目（位于 `0xA8`，每条 8 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SysVarBinding {
    pub sys_id: u16,
    pub scope: u16,
    pub var_idx: u32,
}

/// Table 0 标签表项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelEntry {
    pub code_off: u32,
    pub name: String,
}

/// `BSXScript 3.3` 完整解析结构。
#[derive(Debug, Clone)]
pub struct BsxScript {
    /// 原文件是否经过整文件 `XOR 0xFF` 混淆。
    pub obfuscated: bool,
    /// 原始明文完整字节（用于保持 Header + 系统绑定 + 字节码 + Tables 0..4 零修改回封）。
    raw_plain: Vec<u8>,
    pub hdr: [u32; 42],
    pub arg_stack_cap: u32,
    pub temp_reg_cap: u32,
    pub choice_flag_count: u32,
    pub pub_var_count: u32,
    pub priv_var_count: u32,
    pub ext_var_count: u32,
    pub sys_vars: Vec<SysVarBinding>,
    pub code_off: u32,
    pub code_size: u32,
    pub msg_flag_count: u32,
    pub tables: [TableDesc; 7],
    pub labels: Vec<LabelEntry>,
    pub resources: Vec<String>,
    pub pub_vars: Vec<String>,
    pub priv_vars: Vec<String>,
    pub ext_vars: Vec<String>,
    pub speakers: Vec<String>,
    pub messages: Vec<String>,
}

/// 单个 VM 操作数（`u16 kind, u32 value`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Operand {
    pub kind: u16,
    pub value: u32,
}

/// 反汇编后的单条 VM 指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    pub pc: u32,
    pub op: u8,
    pub len: u32,
    pub kind: InstKind,
}

/// 指令载荷分类（覆盖 `0x00..=0x41` 全部已知指令）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstKind {
    Simple,
    U32(u32),
    I32(i32),
    Unary { dst_tmp: u32, arg: Operand },
    Binary { dst_tmp: u32, lhs: Operand, rhs: Operand },
    TextNarration { msg_id: u32 },
    TextDialogue { msg_id: u32, spk_id: i32 },
    TextDialogueVoice { msg_id: u32, spk_id: i32, voices: Vec<u32> },
    TextDialogueVoiceExt { msg_id: u32, spk_id: i32, extra: i32, voices: Vec<u32> },
    ChoiceAdd { text_id: u32, target_label: u32, flag: u32 },
    MultiAudio { resource_ids: Vec<u32> },
}

/// 从字节码追踪得到的单条文本/选项上下文引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRef {
    pub pc: u32,
    pub scene_label: String,
    pub msg_id: usize,
    pub kind: MessageKind,
    pub speaker_id: Option<usize>,
    pub voices: Vec<String>,
    pub target_label: Option<String>,
}

/// 文本条目的语义种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// `0x1D mode=0` 旁白。
    Narration,
    /// `0x1D mode=1..=3` 对话。
    Dialogue,
    /// `0x33` 分支选项。
    Choice,
}

impl MessageKind {
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Narration => "msg",
            Self::Dialogue => "dlg",
            Self::Choice => "sel",
        }
    }
}

/// 将引擎合成浊点假名私有码位（`U+E040..=U+E0FF`）还原为基础假名（引擎渲染时叠加 `゛`）。
#[must_use]
pub fn decode_synthetic_dakuten(ch: char) -> Option<char> {
    let code = u32::from(ch);
    if (0xE040..=0xE0FF).contains(&code) { char::from_u32((code + 0x5000) & 0xFFFF) } else { None }
}

/// 判断字符是否属于 `bsxx.ttf` 私有符号区间（`U+E000..=U+E004`，如 `U+E000` 爱心 ♥）。
#[must_use]
pub fn is_pua_symbol(ch: char) -> bool {
    matches!(u32::from(ch), 0xE000..=0xE004)
}

/// 统计字符串中出现的 `bsxx.ttf` 私有符号与合成浊点假名数量 `(pua_symbols, synthetic_dakuten)`。
#[must_use]
pub fn count_private_glyphs(s: &str) -> (usize, usize) {
    let mut pua = 0usize;
    let mut dakuten = 0usize;
    for ch in s.chars() {
        if is_pua_symbol(ch) {
            pua += 1;
        } else if decode_synthetic_dakuten(ch).is_some() {
            dakuten += 1;
        }
    }
    (pua, dakuten)
}

impl BsxScript {
    /// 解析 `bsxx.dat` 二进制数据（自动识别并解码可选整文件 `XOR 0xFF` 混淆）。
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(data.len() >= 168, "{}", tr!("bsxx.dat 小于 168 字节头", "bsxx.dat is smaller than 168-byte header"));
        let obfuscated = probe_head(data).ok_or_else(|| anyhow::anyhow!("{}", tr!("不是合法的 BSXScript 3.3 文件", "Not a valid BSXScript 3.3 file")))?;
        let raw_plain: Vec<u8> = if obfuscated { data.iter().map(|&b| !b).collect() } else { data.to_vec() };

        let mut hdr = [0u32; 42];
        for (i, slot) in hdr.iter_mut().enumerate() {
            let b = i * 4;
            *slot = u32::from_le_bytes([raw_plain[b], raw_plain[b + 1], raw_plain[b + 2], raw_plain[b + 3]]);
        }

        let arg_stack_cap = hdr[4];
        let temp_reg_cap = hdr[5];
        let choice_flag_count = hdr[6];
        let pub_var_count = hdr[7];
        let priv_var_count = hdr[8];
        let ext_var_count = hdr[9];
        let sys_var_count = hdr[10] as usize;
        let code_off = hdr[11];
        let code_size = hdr[12];
        let msg_flag_count = hdr[13];

        let sys_end = 168usize.checked_add(sys_var_count.checked_mul(8).context("sys_var table overflow")?).context("sys_var end overflow")?;
        ensure!(
            sys_end <= raw_plain.len() && sys_end <= code_off as usize,
            "{}",
            tr!("bsxx.dat 系统变量绑定表越界", "bsxx.dat system variable binding table out of range")
        );
        let mut sys_vars = Vec::with_capacity(sys_var_count);
        for i in 0..sys_var_count {
            let b = 168 + i * 8;
            sys_vars.push(SysVarBinding {
                sys_id: u16::from_le_bytes([raw_plain[b], raw_plain[b + 1]]),
                scope: u16::from_le_bytes([raw_plain[b + 2], raw_plain[b + 3]]),
                var_idx: u32::from_le_bytes([raw_plain[b + 4], raw_plain[b + 5], raw_plain[b + 6], raw_plain[b + 7]]),
            });
        }

        let code_end = (code_off as usize).checked_add(code_size as usize).context("bytecode range overflow")?;
        ensure!(code_end <= raw_plain.len(), "{}", tr!("bsxx.dat 字节码区超出文件末尾", "bsxx.dat bytecode range exceeds EOF"));

        let mut tables = [TableDesc { idx_off: 0, idx_size: 0, pool_off: 0, pool_size: 0 }; 7];
        for (t, desc) in tables.iter_mut().enumerate() {
            let bi = 14 + t * 4;
            *desc = TableDesc { idx_off: hdr[bi], idx_size: hdr[bi + 1], pool_off: hdr[bi + 2], pool_size: hdr[bi + 3] };
        }

        let labels = read_label_table(&raw_plain, tables[0])?;
        let resources = read_str_table(&raw_plain, tables[1], "Table 1")?;
        let pub_vars = read_str_table(&raw_plain, tables[2], "Table 2")?;
        let priv_vars = read_str_table(&raw_plain, tables[3], "Table 3")?;
        let ext_vars = read_str_table(&raw_plain, tables[4], "Table 4")?;
        let speakers = read_str_table(&raw_plain, tables[5], "Table 5")?;
        let messages = read_str_table(&raw_plain, tables[6], "Table 6")?;

        Ok(Self {
            obfuscated,
            raw_plain,
            hdr,
            arg_stack_cap,
            temp_reg_cap,
            choice_flag_count,
            pub_var_count,
            priv_var_count,
            ext_var_count,
            sys_vars,
            code_off,
            code_size,
            msg_flag_count,
            tables,
            labels,
            resources,
            pub_vars,
            priv_vars,
            ext_vars,
            speakers,
            messages,
        })
    }

    /// 读取脚本头前 16 字节中的引擎版本标识（例如 `BSXScript 3.3`）。
    #[must_use]
    pub fn magic_label(&self) -> String {
        let head = &self.raw_plain[..16.min(self.raw_plain.len())];
        let end = head.iter().position(|&b| b == 0).unwrap_or(head.len());
        String::from_utf8_lossy(&head[..end]).into_owned()
    }

    /// 获取原始字节码切片 `[code_off .. code_off + code_size)`。
    #[must_use]
    pub fn bytecode(&self) -> &[u8] {
        let start = self.code_off as usize;
        let end = start + self.code_size as usize;
        &self.raw_plain[start..end]
    }

    /// 计算与引擎 `sub_473240` 一致的字节码段 32 字符小写 MD5（用于存档兼容性校验）。
    #[must_use]
    pub fn code_md5(&self) -> String {
        md5_hex(self.bytecode())
    }

    /// 全量线性反汇编全部字节码指令（覆盖 `0x00..=0x41`）。
    pub fn disassemble(&self) -> Result<Vec<Instruction>> {
        let code = self.bytecode();
        let mut pc = 0usize;
        let mut out = Vec::with_capacity(code.len() / 8);

        let read_u32 = |at: usize| -> Result<u32> {
            ensure!(at + 4 <= code.len(), "{}", trf!("字节码在 0x{at:X} 处读取 u32 越界", "Bytecode u32 out of bounds at 0x{at:X}"));
            Ok(u32::from_le_bytes([code[at], code[at + 1], code[at + 2], code[at + 3]]))
        };
        let read_u16 = |at: usize| -> Result<u16> {
            ensure!(at + 2 <= code.len(), "{}", trf!("字节码在 0x{at:X} 处读取 u16 越界", "Bytecode u16 out of bounds at 0x{at:X}"));
            Ok(u16::from_le_bytes([code[at], code[at + 1]]))
        };

        while pc < code.len() {
            let op = code[pc];
            let start = pc;
            let kind = match op {
                0x00 | 0x01 | 0x02 | 0x0A | 0x0B | 0x1E..=0x32 | 0x35 | 0x37 | 0x39 | 0x3F | 0x40 | 0x41 => {
                    pc += 1;
                    InstKind::Simple
                }
                0x03 | 0x04 | 0x05 | 0x06 | 0x07 | 0x08 | 0x09 | 0x34 | 0x38 => {
                    let v = read_u32(pc + 1)?;
                    pc += 5;
                    InstKind::U32(v)
                }
                0x36 => {
                    let v = read_u32(pc + 1)? as i32;
                    pc += 5;
                    InstKind::I32(v)
                }
                0x0C..=0x19 | 0x3A..=0x3C => {
                    ensure!(pc + 18 <= code.len(), "{}", trf!("二元指令 0x{op:02X} 在 0x{pc:X} 处截断", "Binary op 0x{op:02X} truncated at 0x{pc:X}"));
                    let dst_tmp = read_u32(pc + 2)?;
                    let lhs = Operand { kind: read_u16(pc + 6)?, value: read_u32(pc + 8)? };
                    let rhs = Operand { kind: read_u16(pc + 12)?, value: read_u32(pc + 14)? };
                    pc += 18;
                    InstKind::Binary { dst_tmp, lhs, rhs }
                }
                0x1A | 0x1B | 0x1C | 0x3D => {
                    ensure!(pc + 12 <= code.len(), "{}", trf!("一元指令 0x{op:02X} 在 0x{pc:X} 处截断", "Unary op 0x{op:02X} truncated at 0x{pc:X}"));
                    let dst_tmp = read_u32(pc + 2)?;
                    let arg = Operand { kind: read_u16(pc + 6)?, value: read_u32(pc + 8)? };
                    pc += 12;
                    InstKind::Unary { dst_tmp, arg }
                }
                0x1D => {
                    ensure!(pc + 6 <= code.len(), "{}", trf!("文本指令 0x1D 在 0x{pc:X} 处截断", "Text op 0x1D truncated at 0x{pc:X}"));
                    let mode = code[pc + 1];
                    let msg_id = read_u32(pc + 2)?;
                    match mode {
                        0 => {
                            pc += 6;
                            InstKind::TextNarration { msg_id }
                        }
                        1 => {
                            let spk_id = read_u32(pc + 6)? as i32;
                            pc += 10;
                            InstKind::TextDialogue { msg_id, spk_id }
                        }
                        2 => {
                            let spk_id = read_u32(pc + 6)? as i32;
                            let vcnt = read_u32(pc + 10)? as usize;
                            let end = pc.checked_add(14).and_then(|v| v.checked_add(vcnt.checked_mul(4)?)).context("0x1D mode=2 overflow")?;
                            ensure!(end <= code.len(), "{}", trf!("文本指令 0x1D mode=2 在 0x{pc:X} 处截断", "Text op 0x1D mode=2 truncated at 0x{pc:X}"));
                            let mut voices = Vec::with_capacity(vcnt);
                            for i in 0..vcnt {
                                voices.push(read_u32(pc + 14 + i * 4)?);
                            }
                            pc = end;
                            InstKind::TextDialogueVoice { msg_id, spk_id, voices }
                        }
                        3 => {
                            let spk_id = read_u32(pc + 6)? as i32;
                            let vcnt = read_u32(pc + 10)? as usize;
                            let extra = read_u32(pc + 14)? as i32;
                            let end = pc.checked_add(18).and_then(|v| v.checked_add(vcnt.checked_mul(4)?)).context("0x1D mode=3 overflow")?;
                            ensure!(end <= code.len(), "{}", trf!("文本指令 0x1D mode=3 在 0x{pc:X} 处截断", "Text op 0x1D mode=3 truncated at 0x{pc:X}"));
                            let mut voices = Vec::with_capacity(vcnt);
                            for i in 0..vcnt {
                                voices.push(read_u32(pc + 18 + i * 4)?);
                            }
                            pc = end;
                            InstKind::TextDialogueVoiceExt { msg_id, spk_id, extra, voices }
                        }
                        _ => bail!("{}", trf!("未知文本指令模式 0x1D mode={mode}（位于 0x{pc:X}）", "Unknown text op 0x1D mode={mode} at 0x{pc:X}")),
                    }
                }
                0x33 => {
                    let text_id = read_u32(pc + 1)?;
                    let target_label = read_u32(pc + 5)?;
                    let flag = read_u32(pc + 9)?;
                    pc += 13;
                    InstKind::ChoiceAdd { text_id, target_label, flag }
                }
                0x3E => {
                    let cnt = read_u32(pc + 1)? as usize;
                    let end = pc.checked_add(5).and_then(|v| v.checked_add(cnt.checked_mul(4)?)).context("0x3E overflow")?;
                    ensure!(end <= code.len(), "{}", trf!("多路音频指令 0x3E 在 0x{pc:X} 处截断", "Multi-audio op 0x3E truncated at 0x{pc:X}"));
                    let mut resource_ids = Vec::with_capacity(cnt);
                    for i in 0..cnt {
                        resource_ids.push(read_u32(pc + 5 + i * 4)?);
                    }
                    pc = end;
                    InstKind::MultiAudio { resource_ids }
                }
                _ => bail!("{}", trf!("未知 BSXScript 操作码 0x{op:02X}（位于 0x{pc:X}）", "Unknown BSXScript opcode 0x{op:02X} at 0x{pc:X}")),
            };
            out.push(Instruction { pc: start as u32, op, len: (pc - start) as u32, kind });
        }
        Ok(out)
    }

    /// 扫描字节码按执行序提取全部 `0x1D` 对话/旁白与 `0x33` 分支选项的上下文归类。
    pub fn extract_message_refs(&self) -> Result<Vec<MessageRef>> {
        let insts = self.disassemble()?;
        let mut refs = Vec::with_capacity(self.messages.len());
        let mut cur_scene = String::new();
        for inst in &insts {
            match &inst.kind {
                InstKind::U32(lid) if inst.op == 0x38 => {
                    if let Some(lbl) = self.labels.get(*lid as usize) {
                        cur_scene.clone_from(&lbl.name);
                    }
                }
                InstKind::TextNarration { msg_id } => {
                    refs.push(MessageRef {
                        pc: inst.pc,
                        scene_label: cur_scene.clone(),
                        msg_id: *msg_id as usize,
                        kind: MessageKind::Narration,
                        speaker_id: None,
                        voices: Vec::new(),
                        target_label: None,
                    });
                }
                InstKind::TextDialogue { msg_id, spk_id } => {
                    let speaker_id = usize::try_from(*spk_id).ok().filter(|&i| i < self.speakers.len());
                    refs.push(MessageRef {
                        pc: inst.pc,
                        scene_label: cur_scene.clone(),
                        msg_id: *msg_id as usize,
                        kind: MessageKind::Dialogue,
                        speaker_id,
                        voices: Vec::new(),
                        target_label: None,
                    });
                }
                InstKind::TextDialogueVoice { msg_id, spk_id, voices } | InstKind::TextDialogueVoiceExt { msg_id, spk_id, voices, .. } => {
                    let speaker_id = usize::try_from(*spk_id).ok().filter(|&i| i < self.speakers.len());
                    let voice_names = voices.iter().filter_map(|&vi| self.resources.get(vi as usize).cloned()).collect();
                    refs.push(MessageRef {
                        pc: inst.pc,
                        scene_label: cur_scene.clone(),
                        msg_id: *msg_id as usize,
                        kind: MessageKind::Dialogue,
                        speaker_id,
                        voices: voice_names,
                        target_label: None,
                    });
                }
                InstKind::ChoiceAdd { text_id, target_label, .. } => {
                    let target = self.labels.get(*target_label as usize).map(|l| l.name.clone());
                    refs.push(MessageRef {
                        pc: inst.pc,
                        scene_label: cur_scene.clone(),
                        msg_id: *text_id as usize,
                        kind: MessageKind::Choice,
                        speaker_id: None,
                        voices: Vec::new(),
                        target_label: target,
                    });
                }
                _ => {}
            }
        }
        Ok(refs)
    }

    /// 格式化完整反汇编文本（带 `#! ` 工具说明头）及用于 GUI 表格/大纲预览的行列表。
    pub fn format_disasm(&self, max_rows: Option<usize>) -> Result<(String, Vec<Row>)> {
        let insts = self.disassemble()?;
        let mut labels_by_pc: HashMap<u32, Vec<&str>> = HashMap::with_capacity(self.labels.len());
        for lbl in &self.labels {
            labels_by_pc.entry(lbl.code_off).or_default().push(&lbl.name);
        }

        let mut text = String::with_capacity(insts.len().min(max_rows.unwrap_or(insts.len())) * 48 + 512);
        let _ = writeln!(text, "#! BSXScript 3.3 disassembly");
        let _ = writeln!(
            text,
            "#! code_size={} code_md5={} obfuscated={} insts={} labels={} speakers={} messages={}",
            self.code_size,
            self.code_md5(),
            self.obfuscated,
            insts.len(),
            self.labels.len(),
            self.speakers.len(),
            self.messages.len()
        );
        let mut line_no = 3usize;
        let mut rows = Vec::with_capacity(insts.len().min(max_rows.unwrap_or(insts.len())));

        let limit = max_rows.unwrap_or(insts.len());
        for inst in insts.iter().take(limit) {
            let lbl_text = labels_by_pc.get(&inst.pc).map(|v| v.join(", ")).unwrap_or_default();
            if !lbl_text.is_empty() {
                let _ = writeln!(text, "{lbl_text}:");
                line_no += 1;
            }
            let mnem = opcode_name(inst.op);
            let (args, comment) = self.format_inst_args(inst);
            let pos = format!("{:06X}", inst.pc);
            if comment.is_empty() {
                if args.is_empty() {
                    let _ = writeln!(text, "  {pos}  {mnem}");
                } else {
                    let _ = writeln!(text, "  {pos}  {mnem} {args}");
                }
            } else if args.is_empty() {
                let _ = writeln!(text, "  {pos}  {mnem}  #! {comment}");
            } else {
                let _ = writeln!(text, "  {pos}  {mnem} {args}  #! {comment}");
            }
            rows.push(Row { pos, label: lbl_text, op: mnem.to_owned(), args, comment, line: line_no, cells: Vec::new() });
            line_no += 1;
        }
        if limit < insts.len() {
            let _ = writeln!(text, "#! ... ({} more instructions omitted in preview; use `scr export` for full dump)", insts.len() - limit);
        }
        Ok((text, rows))
    }

    fn format_operand(&self, op: Operand) -> String {
        match op.kind {
            0x100 => format!("{}", op.value as i32),
            0x101 => format!("0x{:X}", op.value),
            0x102 => self.pub_vars.get(op.value as usize).cloned().unwrap_or_else(|| format!("@{}", op.value)),
            0x103 => self.priv_vars.get(op.value as usize).cloned().unwrap_or_else(|| format!("#{}", op.value)),
            0x104 => format!("[sp+{}]", op.value),
            0x105 => format!("t{}", op.value),
            0x106 => self.ext_vars.get(op.value as usize).cloned().unwrap_or_else(|| format!("${}", op.value)),
            other => format!("op({other:#X}, {})", op.value),
        }
    }

    fn format_inst_args(&self, inst: &Instruction) -> (String, String) {
        match &inst.kind {
            InstKind::Simple => (String::new(), String::new()),
            InstKind::U32(v) => match inst.op {
                0x03 | 0x07 | 0x08 | 0x09 | 0x38 => {
                    let name = self.labels.get(*v as usize).map_or("", |l| l.name.as_str());
                    (format!("label[{v}]"), name.to_owned())
                }
                0x04..=0x06 => (format!("0x{v:06X}"), String::new()),
                _ => (format!("{v}"), String::new()),
            },
            InstKind::I32(v) => {
                let note = usize::try_from(*v).ok().and_then(|i| self.labels.get(i)).map_or("", |l| l.name.as_str());
                (format!("{v}"), note.to_owned())
            }
            InstKind::Unary { dst_tmp, arg } => (format!("t{dst_tmp}, {}", self.format_operand(*arg)), String::new()),
            InstKind::Binary { dst_tmp, lhs, rhs } => {
                let mut note = String::new();
                // 压栈 `0x104` 且右值为立即数时，若在资源池范围内附注参考名
                if inst.op == 0x12
                    && lhs.kind == 0x104
                    && matches!(rhs.kind, 0x100 | 0x101)
                    && let Some(res) = self.resources.get(rhs.value as usize)
                {
                    note = format!("res? \"{res}\"");
                }
                (format!("t{dst_tmp}, {}, {}", self.format_operand(*lhs), self.format_operand(*rhs)), note)
            }
            InstKind::TextNarration { msg_id } => {
                let txt = self.messages.get(*msg_id as usize).map_or("", String::as_str);
                (format!("m0 msg[{msg_id}]"), txt.to_owned())
            }
            InstKind::TextDialogue { msg_id, spk_id } => {
                let spk = usize::try_from(*spk_id).ok().and_then(|i| self.speakers.get(i)).map_or("", String::as_str);
                let txt = self.messages.get(*msg_id as usize).map_or("", String::as_str);
                (format!("m1 msg[{msg_id}] spk[{spk_id}]"), format!("{spk}: {txt}"))
            }
            InstKind::TextDialogueVoice { msg_id, spk_id, voices } => {
                let spk = usize::try_from(*spk_id).ok().and_then(|i| self.speakers.get(i)).map_or("", String::as_str);
                let txt = self.messages.get(*msg_id as usize).map_or("", String::as_str);
                let vs: Vec<&str> = voices.iter().filter_map(|&vi| self.resources.get(vi as usize).map(String::as_str)).collect();
                (format!("m2 msg[{msg_id}] spk[{spk_id}] voice=[{}]", vs.join(",")), format!("{spk}: {txt}"))
            }
            InstKind::TextDialogueVoiceExt { msg_id, spk_id, extra, voices } => {
                let spk = usize::try_from(*spk_id).ok().and_then(|i| self.speakers.get(i)).map_or("", String::as_str);
                let txt = self.messages.get(*msg_id as usize).map_or("", String::as_str);
                let vs: Vec<&str> = voices.iter().filter_map(|&vi| self.resources.get(vi as usize).map(String::as_str)).collect();
                (format!("m3 msg[{msg_id}] spk[{spk_id}] ext={extra} voice=[{}]", vs.join(",")), format!("{spk}: {txt}"))
            }
            InstKind::ChoiceAdd { text_id, target_label, flag } => {
                let lbl = self.labels.get(*target_label as usize).map_or("", |l| l.name.as_str());
                let txt = self.messages.get(*text_id as usize).map_or("", String::as_str);
                (format!("msg[{text_id}] -> {lbl} (flag={flag})"), txt.to_owned())
            }
            InstKind::MultiAudio { resource_ids } => {
                let names: Vec<&str> = resource_ids.iter().filter_map(|&vi| self.resources.get(vi as usize).map(String::as_str)).collect();
                (format!("[{}]", names.join(", ")), String::new())
            }
        }
    }

    /// 重建 Table 5（说话人）与 Table 6（正文/选项）字符串池并回封 `bsxx.dat`。
    ///
    /// 严格保持字节码段 `[code_off .. code_off + code_size)` 与 Tables 0..4 逐字节不动，
    /// 确保字节码 MD5 完全不变，原版存档 100% 兼容，同时正确更新 `hdr[34..42]` 并维持 16 字节节对齐。
    pub fn rebuild_strings(&self, new_speakers: &[String], new_messages: &[String]) -> Result<Vec<u8>> {
        ensure!(
            new_speakers.len() == self.speakers.len(),
            "{}",
            trf!("说话人条数 {} 与原脚本 {} 不一致", "Speaker count {} mismatches original {}", new_speakers.len(), self.speakers.len())
        );
        ensure!(
            new_messages.len() == self.messages.len(),
            "{}",
            trf!("消息条数 {} 与原脚本 {} 不一致", "Message count {} mismatches original {}", new_messages.len(), self.messages.len())
        );

        // 计算前置不变区末尾：覆盖头、系统变量绑定表、字节码段及 Tables 0..4
        let mut prefix_end = (self.code_off as usize) + (self.code_size as usize);
        for desc in &self.tables[0..5] {
            let ie = (desc.idx_off as usize) + (desc.idx_size as usize);
            let pe = (desc.pool_off as usize) + (desc.pool_size as usize);
            prefix_end = prefix_end.max(ie).max(pe);
        }
        let t5_orig = self.tables[5].idx_off as usize;
        let copy_end = if t5_orig >= prefix_end && t5_orig <= self.raw_plain.len() { t5_orig } else { prefix_end.min(self.raw_plain.len()) };

        let mut out = Vec::with_capacity(copy_end + new_messages.len() * 64 + 4096);
        out.extend_from_slice(&self.raw_plain[..copy_end]);
        pad_align_16(&mut out);

        // 重建 Table 5（说话人）
        let (t5_idx, t5_pool) = build_utf16_table(new_speakers)?;
        let t5_idx_off = u32::try_from(out.len()).context("Table 5 index offset overflow")?;
        let t5_idx_size = u32::try_from(t5_idx.len()).context("Table 5 index size overflow")?;
        out.extend_from_slice(&t5_idx);
        pad_align_16(&mut out);
        let t5_pool_off = u32::try_from(out.len()).context("Table 5 pool offset overflow")?;
        let t5_pool_size = u32::try_from(t5_pool.len()).context("Table 5 pool size overflow")?;
        out.extend_from_slice(&t5_pool);
        pad_align_16(&mut out);

        // 重建 Table 6（正文与选项）
        let (t6_idx, t6_pool) = build_utf16_table(new_messages)?;
        let t6_idx_off = u32::try_from(out.len()).context("Table 6 index offset overflow")?;
        let t6_idx_size = u32::try_from(t6_idx.len()).context("Table 6 index size overflow")?;
        out.extend_from_slice(&t6_idx);
        pad_align_16(&mut out);
        let t6_pool_off = u32::try_from(out.len()).context("Table 6 pool offset overflow")?;
        let t6_pool_size = u32::try_from(t6_pool.len()).context("Table 6 pool size overflow")?;
        out.extend_from_slice(&t6_pool);

        // 同步更新头中 hdr[34..42]（含 hdr[37] 与 hdr[41]）
        let mut new_hdr = self.hdr;
        new_hdr[34] = t5_idx_off;
        new_hdr[35] = t5_idx_size;
        new_hdr[36] = t5_pool_off;
        new_hdr[37] = t5_pool_size;
        new_hdr[38] = t6_idx_off;
        new_hdr[39] = t6_idx_size;
        new_hdr[40] = t6_pool_off;
        new_hdr[41] = t6_pool_size;
        for (i, &w) in new_hdr.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }

        if self.obfuscated {
            for b in &mut out {
                *b = !*b;
            }
        }
        Ok(out)
    }

    /// 统计按标签边界对齐的标签数量 `(命中指令边界数, 标签总数)`。
    pub fn label_alignment_stats(&self) -> Result<(usize, usize)> {
        let insts = self.disassemble()?;
        let mut pcs: BTreeMap<u32, ()> = BTreeMap::new();
        for inst in &insts {
            pcs.insert(inst.pc, ());
        }
        let aligned = self.labels.iter().filter(|l| pcs.contains_key(&l.code_off)).count();
        Ok((aligned, self.labels.len()))
    }
}

fn pad_align_16(buf: &mut Vec<u8>) {
    let rem = buf.len() % 16;
    if rem != 0 {
        buf.resize(buf.len() + (16 - rem), 0);
    }
}

fn build_utf16_table(items: &[String]) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut idx = Vec::with_capacity(items.len() * 4);
    let mut pool = Vec::with_capacity(items.len() * 32);
    for s in items {
        let wchar_off = u32::try_from(pool.len() / 2).context("UTF-16LE pool offset overflow")?;
        idx.extend_from_slice(&wchar_off.to_le_bytes());
        push_utf16le_nul(&mut pool, s);
    }
    Ok((idx, pool))
}

fn read_utf16_at(data: &[u8], byte_pos: usize) -> Result<String> {
    ensure!(byte_pos <= data.len(), "{}", trf!("字符串偏移 0x{byte_pos:X} 越界", "String offset 0x{byte_pos:X} out of bounds"));
    let mut pos = byte_pos;
    let mut units = Vec::new();
    while pos + 2 <= data.len() {
        let u = u16::from_le_bytes([data[pos], data[pos + 1]]);
        if u == 0 {
            return Ok(String::from_utf16_lossy(&units));
        }
        units.push(u);
        pos += 2;
    }
    Ok(String::from_utf16_lossy(&units))
}

fn read_label_table(data: &[u8], desc: TableDesc) -> Result<Vec<LabelEntry>> {
    let idx_off = desc.idx_off as usize;
    let idx_end = idx_off.checked_add(desc.idx_size as usize).context("Table 0 index overflow")?;
    ensure!(idx_end <= data.len(), "{}", tr!("bsxx.dat Table 0 索引越界", "bsxx.dat Table 0 index out of bounds"));
    let count = (desc.idx_size as usize) / 8;
    let pool_off = desc.pool_off as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = idx_off + i * 8;
        let code_off = u32::from_le_bytes([data[b], data[b + 1], data[b + 2], data[b + 3]]);
        let name_woff = u32::from_le_bytes([data[b + 4], data[b + 5], data[b + 6], data[b + 7]]) as usize;
        let byte_pos = pool_off.checked_add(name_woff.checked_mul(2).context("Table 0 wchar overflow")?).context("Table 0 pool overflow")?;
        let name = read_utf16_at(data, byte_pos)?;
        out.push(LabelEntry { code_off, name });
    }
    Ok(out)
}

fn read_str_table(data: &[u8], desc: TableDesc, label: &str) -> Result<Vec<String>> {
    let idx_off = desc.idx_off as usize;
    let idx_end = idx_off.checked_add(desc.idx_size as usize).with_context(|| format!("{label} index overflow"))?;
    ensure!(idx_end <= data.len(), "{}", trf!("bsxx.dat {label} 索引越界", "bsxx.dat {label} index out of bounds"));
    let count = (desc.idx_size as usize) / 4;
    let pool_off = desc.pool_off as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = idx_off + i * 4;
        let woff = u32::from_le_bytes([data[b], data[b + 1], data[b + 2], data[b + 3]]) as usize;
        let byte_pos =
            pool_off.checked_add(woff.checked_mul(2).with_context(|| format!("{label} wchar overflow"))?).with_context(|| format!("{label} pool overflow"))?;
        out.push(read_utf16_at(data, byte_pos)?);
    }
    Ok(out)
}

/// 返回指令操作码助记符（覆盖 `0x00..=0x41`）。
#[must_use]
pub const fn opcode_name(op: u8) -> &'static str {
    match op {
        0x00 => "RESET",
        0x01 => "EXIT_FORCE",
        0x02 => "EXIT_ASK",
        0x03 => "JMP_LABEL",
        0x04 => "JMP",
        0x05 => "JNZ",
        0x06 => "JZ",
        0x07 => "HOOK_OFF",
        0x08 => "HOOK_ON",
        0x09 => "CALL",
        0x0A => "RET",
        0x0B => "SP_RESET",
        0x0C => "CMP_GT",
        0x0D => "CMP_LT",
        0x0E => "CMP_GE",
        0x0F => "CMP_LE",
        0x10 => "CMP_NE",
        0x11 => "CMP_EQ",
        0x12 => "MOV",
        0x13 => "BIT_OR",
        0x14 => "BIT_AND",
        0x15 => "ADD",
        0x16 => "SUB",
        0x17 => "MUL",
        0x18 => "DIV",
        0x19 => "MOD",
        0x1A => "NEG",
        0x1B => "INC",
        0x1C => "DEC",
        0x1D => "TEXT",
        0x1E => "SPRITE_LOAD",
        0x1F => "IMG_LOAD",
        0x20 => "OBJ_OP20",
        0x21 => "OBJ_SHOW",
        0x22 => "OBJ_DEL",
        0x23 => "OBJ_MOVE",
        0x24 => "OBJ_SCALE",
        0x25 => "CG_UNLOCK",
        0x26 => "WIN_CTRL",
        0x27 => "TRANSITION",
        0x28 => "FILTER",
        0x29 => "STAGE_OP29",
        0x2A => "ANIM_CTRL",
        0x2B => "SCREEN_COLOR",
        0x2C => "BGM_PLAY",
        0x2D => "BGM_STOP",
        0x2E => "SE_PLAY",
        0x2F => "SE_STOP",
        0x30 => "VOICE_CTRL",
        0x31 => "VOICE_STOP",
        0x32 => "SE_LOOP",
        0x33 => "CHOICE_ADD",
        0x34 => "CHOICE_SHOW",
        0x35 => "WAIT",
        0x36 => "REPLAY_UNLOCK",
        0x37 => "STAGE_SWITCH",
        0x38 => "LABEL_ENTER",
        0x39 => "LAYER_LOAD",
        0x3A => "BIT_XOR",
        0x3B => "SHL",
        0x3C => "SHR",
        0x3D => "BIT_NOT",
        0x3E => "MULTI_AUDIO",
        0x3F => "ATTACH",
        0x40 => "STAGE_EXEC",
        0x41 => "YIELD",
        _ => "UNKNOWN",
    }
}

/// 构造一个合法的合成 `BSXScript 3.3` 二进制脚本（供单元测试与插件环回验证使用）。
#[cfg(test)]
#[must_use]
pub fn build_synthetic_script(labels: &[&str], speakers: &[&str], messages: &[&str]) -> Vec<u8> {
    let mut code = Vec::new();
    let mut label_pcs = Vec::new();
    for i in 0..labels.len() {
        label_pcs.push(code.len() as u32);
        code.push(0x38);
        code.extend_from_slice(&(i as u32).to_le_bytes());
        if i == 0 {
            for (mi, _) in messages.iter().enumerate() {
                if !speakers.is_empty() && mi % 2 == 0 {
                    code.push(0x1D);
                    code.push(1); // dialogue no voice
                    code.extend_from_slice(&(mi as u32).to_le_bytes());
                    code.extend_from_slice(&0i32.to_le_bytes());
                } else {
                    code.push(0x1D);
                    code.push(0); // narration
                    code.extend_from_slice(&(mi as u32).to_le_bytes());
                }
            }
        }
    }
    code.push(0x0A); // RET

    let mut out = vec![0u8; 0x100];
    let code_off = 0x100u32;
    let code_size = code.len() as u32;
    out.extend_from_slice(&code);
    pad_align_16(&mut out);

    // Table 0: labels
    let t0_idx_off = out.len() as u32;
    let mut t0_pool = Vec::new();
    let mut t0_idx = Vec::new();
    for (i, &l) in labels.iter().enumerate() {
        let woff = (t0_pool.len() / 2) as u32;
        t0_idx.extend_from_slice(&label_pcs[i].to_le_bytes());
        t0_idx.extend_from_slice(&woff.to_le_bytes());
        push_utf16le_nul(&mut t0_pool, l);
    }
    let t0_idx_size = t0_idx.len() as u32;
    out.extend_from_slice(&t0_idx);
    pad_align_16(&mut out);
    let t0_pool_off = out.len() as u32;
    let t0_pool_size = t0_pool.len() as u32;
    out.extend_from_slice(&t0_pool);
    pad_align_16(&mut out);

    let empty_off = out.len() as u32;

    // Table 5: speakers
    let spk_owned: Vec<String> = speakers.iter().map(|s| (*s).to_owned()).collect();
    let (t5_idx, t5_pool) = build_utf16_table(&spk_owned).unwrap();
    let t5_idx_off = out.len() as u32;
    let t5_idx_size = t5_idx.len() as u32;
    out.extend_from_slice(&t5_idx);
    pad_align_16(&mut out);
    let t5_pool_off = out.len() as u32;
    let t5_pool_size = t5_pool.len() as u32;
    out.extend_from_slice(&t5_pool);
    pad_align_16(&mut out);

    // Table 6: messages
    let msg_owned: Vec<String> = messages.iter().map(|s| (*s).to_owned()).collect();
    let (t6_idx, t6_pool) = build_utf16_table(&msg_owned).unwrap();
    let t6_idx_off = out.len() as u32;
    let t6_idx_size = t6_idx.len() as u32;
    out.extend_from_slice(&t6_idx);
    pad_align_16(&mut out);
    let t6_pool_off = out.len() as u32;
    let t6_pool_size = t6_pool.len() as u32;
    out.extend_from_slice(&t6_pool);

    out[0..16].copy_from_slice(BSX_MAGIC);
    let mut hdr = [0u32; 42];
    hdr[4] = 1024;
    hdr[5] = 2;
    hdr[11] = code_off;
    hdr[12] = code_size;
    hdr[13] = messages.len() as u32;
    hdr[14] = t0_idx_off;
    hdr[15] = t0_idx_size;
    hdr[16] = t0_pool_off;
    hdr[17] = t0_pool_size;
    for t in 1..5 {
        hdr[14 + t * 4] = empty_off;
        hdr[14 + t * 4 + 2] = empty_off;
    }
    hdr[34] = t5_idx_off;
    hdr[35] = t5_idx_size;
    hdr[36] = t5_pool_off;
    hdr[37] = t5_pool_size;
    hdr[38] = t6_idx_off;
    hdr[39] = t6_idx_size;
    hdr[40] = t6_pool_off;
    hdr[41] = t6_pool_size;
    for (i, &w) in hdr.iter().enumerate().skip(4) {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_disasm_obfuscation_and_md5_preserving_rebuild() {
        let plain = build_synthetic_script(&["L00_001"], &["芳乃", "\\B"], &["「おはよう\u{E000}」", "地の文\\n二行目"]);
        let script = BsxScript::parse(&plain).unwrap();
        assert!(!script.obfuscated);
        let orig_md5 = script.code_md5();
        let insts = script.disassemble().unwrap();
        assert_eq!(insts.len(), 4);
        assert_eq!(script.label_alignment_stats().unwrap(), (1, 1));
        let refs = script.extract_message_refs().unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].kind, MessageKind::Dialogue);
        assert_eq!(refs[1].kind, MessageKind::Narration);

        // 重建字符串池并校验字节码 MD5 严格不变
        let new_spk = vec!["芳乃".to_owned(), "\\B".to_owned()];
        let new_msg = vec!["「早上好\u{E000}」".to_owned(), "旁白\\n第二行".to_owned()];
        let rebuilt = script.rebuild_strings(&new_spk, &new_msg).unwrap();
        let script2 = BsxScript::parse(&rebuilt).unwrap();
        assert_eq!(script2.code_md5(), orig_md5);
        assert_eq!(script2.messages, new_msg);

        // 整文件 XOR 0xFF 混淆识别与还原回封
        let obf: Vec<u8> = plain.iter().map(|&b| !b).collect();
        let s_obf = BsxScript::parse(&obf).unwrap();
        assert!(s_obf.obfuscated);
        assert_eq!(s_obf.code_md5(), orig_md5);
        let obf_rebuilt = s_obf.rebuild_strings(&new_spk, &new_msg).unwrap();
        assert_eq!(probe_head(&obf_rebuilt), Some(true));
        assert_eq!(BsxScript::parse(&obf_rebuilt).unwrap().code_md5(), orig_md5);
    }

    #[test]
    fn private_glyph_helpers() {
        assert!(is_pua_symbol('\u{E000}'));
        assert_eq!(decode_synthetic_dakuten('\u{E04A}'), Some('お'));
        assert_eq!(decode_synthetic_dakuten('\u{E0AA}'), Some('オ'));
        assert_eq!(count_private_glyphs("あ\u{E000}\u{E04A}い"), (1, 1));
    }
}
