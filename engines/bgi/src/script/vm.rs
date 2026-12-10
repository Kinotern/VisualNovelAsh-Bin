//! BGI / Ethornell 双虚拟机（v1 剧本 VM + `._bp` 紧凑系统 VM）与扩展指令自动分析：
//! - 解析 `ipl._bp` 中的 `ext_ff_f0(slot, arc, script)` 注册表，自动还原 `._bp` 扩展操作码（`0xFF40..`）绑定的脚本名；
//! - 自动识别 `scrdrv._bp` 初始化的 v1 操作码分派表（基址与表长），扫描 `sysprg` 中各 `._bp` 模块还原全量注册操作码与处理入口；
//! - 结合剧本自带的 `f_NotifyOfFunctionName`（`0x0FB`）与静态官方表，自动还原 `0x400..0x5FF` 扩展指令的官方函数名；
//! - 结果序列化缓存于 `engine/bgi/index`，冷分析并行执行，二次打开毫秒级返回。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use vnab_core::browse::Media;
use vnab_core::cache::{self, Stamp};
use vnab_core::encoding::Codepage;

use crate::game::{BgiData, probe_archive_media};
use crate::script::bp::{self, BpArg, BpScript};
use crate::script::opcodes;
use crate::script::v1::{self, V1Val};
use crate::script::{self, ScriptKind};
use crate::viewer::MediaCache;

const VM_CACHE_SCOPE: cache::Scope<'static> = cache::Scope::engine("bgi", cache::kind::INDEX);
const VM_CACHE_MAGIC: &[u8; 16] = b"VNAB_BGI_VM0003\0";

/// 一条 v1 扩展操作码（`0x400..0x5FF`）的解析记录。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct V1ExtOp {
    pub op: u32,
    pub calls: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
}

/// 一条 `._bp` 扩展操作码（`0xFFxx`，不含注册指令 `0xFFF0` 本身）的解析记录。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BpExtOp {
    pub op: u32,
    pub calls: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<String>,
}

/// 整部 BGI 游戏的双虚拟机与扩展指令概况。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmProfile {
    pub v1_scripts: usize,
    pub bp_scripts: usize,
    #[serde(default)]
    pub v1_imports: Vec<String>,
    pub v1_registered_total: usize,
    pub v1_table_len: usize,
    #[serde(default)]
    pub v1_ext_ops: Vec<V1ExtOp>,
    #[serde(default)]
    pub bp_ext_ops: Vec<BpExtOp>,
    #[serde(default)]
    pub failed_scripts: usize,
    #[serde(default)]
    pub failed_samples: Vec<String>,
}

impl VmProfile {
    #[must_use]
    pub fn v1_ext_registered(&self) -> usize {
        self.v1_ext_ops.iter().filter(|e| e.handler.is_some()).count()
    }

    #[must_use]
    pub fn v1_ext_used(&self) -> usize {
        self.v1_ext_ops.iter().filter(|e| e.calls > 0).count()
    }

    #[must_use]
    pub fn bp_ext_registered(&self) -> usize {
        self.bp_ext_ops.iter().filter(|e| e.script.is_some()).count()
    }

    #[must_use]
    pub fn bp_ext_used(&self) -> usize {
        self.bp_ext_ops.iter().filter(|e| e.calls > 0).count()
    }
}

fn cache_key(data: &BgiData) -> String {
    let mut stamp = Stamp::for_scope(VM_CACHE_SCOPE, 1);
    stamp.u64(data.archives.len() as u64);
    for (_, arc) in &data.archives {
        stamp.file(&arc.path);
        stamp.u64(arc.entries.len() as u64);
    }
    stamp.finish_hex()
}

fn read_cached(data: &BgiData) -> Option<VmProfile> {
    let key = cache_key(data);
    let bytes = cache::read_bytes(VM_CACHE_SCOPE, &key, VM_CACHE_MAGIC)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    toml::from_str(text).ok()
}

fn write_cached(data: &BgiData, profile: &VmProfile) {
    let Some((_, first)) = data.archives.first() else { return };
    let Ok(text) = toml::to_string(profile) else { return };
    let key = cache_key(data);
    let _ = cache::write_bytes_for(VM_CACHE_SCOPE, &key, VM_CACHE_MAGIC, text.as_bytes(), &first.path);
}

enum ParsedScript {
    V1 { imports: Vec<String>, calls_4xx: Vec<(u32, usize)>, fn_names: Vec<(u32, String)> },
    Bp { name: String, bp_regs: Vec<(u32, String, String)>, ff_calls: Vec<(u32, usize)>, parsed: Option<BpScript> },
    Failed(String),
}

fn is_ascii_ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_v1_summary(label: &str, bytes: &[u8]) -> ParsedScript {
    let parsed = match v1::parse(bytes, Codepage::Cp932) {
        Ok(p) => p,
        Err(e) => return ParsedScript::Failed(format!("{label}: {e:#}")),
    };
    let mut calls_map: BTreeMap<u32, usize> = BTreeMap::new();
    let mut fn_names: Vec<(u32, String)> = Vec::new();
    let mut pending_fn: Option<String> = None;

    for (idx, inst) in parsed.insts.iter().enumerate() {
        let op = inst.op;
        if (0x400..0x600).contains(&op) {
            *calls_map.entry(op).or_default() += 1;
        }
        if op == 0x0FB {
            // f_NotifyOfFunctionName()：向上找紧邻的 push_string("FuncName")
            pending_fn = None;
            for back in 1..=3 {
                if let Some(prev) = idx.checked_sub(back).and_then(|j| parsed.insts.get(j))
                    && prev.op == 0x003
                    && let Some(V1Val::String { text, .. }) = prev.args.first()
                {
                    if is_ascii_ident(text) {
                        pending_fn = Some(text.clone());
                    }
                    break;
                }
            }
            continue;
        }
        if op < 0x080 || matches!(op, 0x0FD | 0x0FE) {
            continue;
        }
        if let Some(name) = pending_fn.take()
            && (0x400..0x600).contains(&op)
        {
            fn_names.push((op, name));
        }
    }

    ParsedScript::V1 { imports: parsed.header.imports, calls_4xx: calls_map.into_iter().collect(), fn_names }
}

fn parse_bp_summary(label: &str, member_name: &str, bytes: &[u8]) -> ParsedScript {
    let parsed = match bp::parse(bytes, Codepage::Cp932) {
        Ok(p) => p,
        Err(e) => return ParsedScript::Failed(format!("{label}: {e:#}")),
    };
    let mut bp_regs = Vec::new();
    let mut ff_map: BTreeMap<u32, usize> = BTreeMap::new();
    let mut may_dispatch = false;

    for (idx, inst) in parsed.insts.iter().enumerate() {
        let op = inst.opcode;
        if op == 0xFFF0 {
            // ext_ff_f0(slot, archive_name, script_name)
            if idx >= 3 {
                let slot = parsed.insts[idx - 3].args.first().and_then(|a| match a {
                    BpArg::Int(v) if (0..=0xFF).contains(v) => Some(*v as u32),
                    _ => None,
                });
                let arc = parsed.insts[idx - 2].args.first().and_then(|a| match a {
                    BpArg::DataString { text, .. } => Some(text.clone()),
                    _ => None,
                });
                let scr = parsed.insts[idx - 1].args.first().and_then(|a| match a {
                    BpArg::DataString { text, .. } => Some(text.clone()),
                    _ => None,
                });
                if let (Some(slot), Some(arc), Some(scr)) = (slot, arc, scr) {
                    bp_regs.push((0xFF00 | slot, arc, scr));
                }
            }
        } else if (0xFF00..=0xFFFF).contains(&op) {
            *ff_map.entry(op).or_default() += 1;
        }

        if !may_dispatch {
            if op == 0x05
                && let Some(BpArg::DataString { text, .. }) = inst.args.first()
                && text.contains("未定義の命令コード")
            {
                may_dispatch = true;
            } else if op == 0x06 && idx > 0 && parsed.insts[idx - 1].opcode == 0x02 && parsed.insts.get(idx + 1).is_some_and(|n| n.opcode == 0x09) {
                may_dispatch = true;
            }
        }
    }

    ParsedScript::Bp { name: member_name.to_owned(), bp_regs, ff_calls: ff_map.into_iter().collect(), parsed: may_dispatch.then_some(parsed) }
}

/// 从 `scrdrv._bp`（含 `"未定義の命令コード"` 的脚本）自动定位 v1 分派表 `(基址, 表长)`。
fn discover_v1_dispatch_table(bps: &[(String, BpScript)]) -> Option<(u64, usize)> {
    let (_, drv) = bps.iter().find(|(n, s)| {
        n.eq_ignore_ascii_case("scrdrv._bp")
            || s.insts.iter().any(|ins| matches!(ins.args.first(), Some(BpArg::DataString { text, .. }) if text.contains("未定義の命令コード")))
    })?;

    let err_idx = drv.insts.iter().position(|ins| matches!(ins.args.first(), Some(BpArg::DataString { text, .. }) if text.contains("未定義の命令コード")))?;
    let mut fn_start_idx = err_idx;
    while fn_start_idx > 0 && drv.insts[fn_start_idx - 1].opcode != 0x17 {
        fn_start_idx -= 1;
    }
    let undef_off = drv.insts[fn_start_idx].offset;

    for (i, ins) in drv.insts.iter().enumerate() {
        if ins.opcode != 0x06 || ins.args.first() != Some(&BpArg::CodeTarget(undef_off)) {
            continue;
        }
        if drv.insts.get(i + 1).is_none_or(|n| n.opcode != 0x09) {
            continue;
        }
        let mut base: Option<u64> = None;
        for back in 1..=3 {
            let Some(prev) = i.checked_sub(back).and_then(|j| drv.insts.get(j)) else { break };
            if prev.opcode == 0xF8
                && let (Some(BpArg::Int(addr)), Some(BpArg::Int(4))) = (prev.args.first(), prev.args.get(2))
                && *addr > 0
            {
                base = Some(*addr as u64);
                break;
            }
            if prev.opcode == 0x02
                && let Some(BpArg::Int(addr)) = prev.args.first()
                && *addr > 0
                && drv.insts.get(i - back + 1).is_some_and(|n| n.opcode == 0x1B && n.args.get(1) == Some(&BpArg::Int(4)))
            {
                base = Some(*addr as u64);
                break;
            }
        }
        let Some(base) = base else { continue };
        let mut len = 1280usize;
        for fwd in 2..=8 {
            let Some(next) = drv.insts.get(i + fwd) else { break };
            if matches!(next.opcode, 0xDC | 0x37)
                && let Some(BpArg::Int(bound)) = next.args.last()
                && (256..=4096).contains(bound)
            {
                len = *bound as usize;
                break;
            }
        }
        return Some((base, len));
    }
    None
}

/// 扫描全部 `._bp` 脚本，还原 v1 分派表中每个操作码的 `模块@L偏移`。
fn collect_v1_dispatch(bps: &[(String, BpScript)], base: u64, table_len: usize) -> BTreeMap<u32, String> {
    let end = base.saturating_add((table_len as u64) * 4);
    let mut map = BTreeMap::new();
    for (mod_name, script) in bps {
        let insts = &script.insts;
        for i in 0..insts.len().saturating_sub(2) {
            if insts[i].opcode != 0x02 || insts[i + 1].opcode != 0x06 || insts[i + 2].opcode != 0x09 {
                continue;
            }
            let (Some(BpArg::Int(addr)), Some(BpArg::CodeTarget(target))) = (insts[i].args.first(), insts[i + 1].args.first()) else {
                continue;
            };
            if *addr < 0 {
                continue;
            }
            let a = *addr as u64;
            if a >= base && a < end && (a - base).is_multiple_of(4) {
                let op = ((a - base) / 4) as u32;
                map.insert(op, format!("{mod_name}@L{target:05x}"));
            }
        }
    }
    map
}

/// 分析一部 BGI 游戏的双虚拟机与扩展指令概况（自动命中/写入 `engine/bgi/index` 缓存）。
#[must_use]
pub fn analyze(data: &BgiData) -> VmProfile {
    analyze_with_media(data, None)
}

/// 浏览器传入共享媒体缓存，避免概览分析和图库同时重复扫描同一封包。
#[must_use]
pub fn analyze_with_media(data: &BgiData, media_cache: Option<&MediaCache>) -> VmProfile {
    if data.archives.is_empty() {
        return VmProfile::default();
    }
    if let Some(cached) = read_cached(data) {
        return cached;
    }

    // 按有效成员（以最后挂载的封包为准）筛出全部脚本成员。
    let script_jobs: Vec<(usize, usize)> = data
        .archives
        .par_iter()
        .enumerate()
        .flat_map_iter(|(ai, (_, arc))| {
            let media = match media_cache {
                Some(cache) => cache.get_or_probe(arc),
                None => Arc::new(probe_archive_media(arc)),
            };
            media
                .iter()
                .copied()
                .enumerate()
                .filter_map(move |(mi, m)| {
                    if m != Media::Script {
                        return None;
                    }
                    let e = &arc.entries[mi];
                    let norm = if e.name.contains('\\') { e.name.replace('\\', "/").to_ascii_lowercase() } else { e.name.to_ascii_lowercase() };
                    (data.by_member.get(&norm) == Some(&(ai, mi))).then_some((ai, mi))
                })
                .collect::<Vec<_>>()
        })
        .collect();

    let parsed: Vec<ParsedScript> = script_jobs
        .par_iter()
        .map(|&(ai, mi)| {
            let (arc_key, arc) = &data.archives[ai];
            let member = &arc.entries[mi].name;
            let label = format!("{arc_key}/{member}");
            let (bytes, _) = match arc.read_unwrapped(mi) {
                Ok(v) => v,
                Err(e) => return ParsedScript::Failed(format!("{label}: {e:#}")),
            };
            match script::detect(&bytes) {
                Some(ScriptKind::CompiledV1) => parse_v1_summary(&label, &bytes),
                Some(ScriptKind::CompactBp) => parse_bp_summary(&label, member, &bytes),
                None => ParsedScript::Failed(format!("{label}: unrecognized script header")),
            }
        })
        .collect();

    let mut v1_scripts = 0usize;
    let mut bp_scripts = 0usize;
    let mut failed_scripts = 0usize;
    let mut failed_samples: Vec<String> = Vec::new();
    let mut import_counts: HashMap<String, usize> = HashMap::new();
    let mut v1_calls: BTreeMap<u32, usize> = BTreeMap::new();
    let mut v1_fn_votes: HashMap<u32, HashMap<String, usize>> = HashMap::new();
    let mut bp_regs: BTreeMap<u32, (String, String)> = BTreeMap::new();
    let mut bp_calls: BTreeMap<u32, usize> = BTreeMap::new();
    let mut dispatch_bps: Vec<(String, BpScript)> = Vec::new();

    for item in parsed {
        match item {
            ParsedScript::V1 { imports, calls_4xx, fn_names } => {
                v1_scripts += 1;
                for imp in imports {
                    *import_counts.entry(imp).or_default() += 1;
                }
                for (op, cnt) in calls_4xx {
                    *v1_calls.entry(op).or_default() += cnt;
                }
                for (op, name) in fn_names {
                    *v1_fn_votes.entry(op).or_default().entry(name).or_default() += 1;
                }
            }
            ParsedScript::Bp { name, bp_regs: regs, ff_calls, parsed } => {
                bp_scripts += 1;
                for (op, arc, scr) in regs {
                    bp_regs.insert(op, (arc, scr));
                }
                for (op, cnt) in ff_calls {
                    *bp_calls.entry(op).or_default() += cnt;
                }
                if let Some(p) = parsed {
                    dispatch_bps.push((name, p));
                }
            }
            ParsedScript::Failed(msg) => {
                failed_scripts += 1;
                if failed_samples.len() < 8 {
                    failed_samples.push(msg);
                }
            }
        }
    }

    let mut imports_sorted: Vec<(String, usize)> = import_counts.into_iter().collect();
    imports_sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let v1_imports: Vec<String> = imports_sorted.into_iter().take(4).map(|(k, _)| k).collect();

    let (v1_table_len, v1_dispatch) = match discover_v1_dispatch_table(&dispatch_bps) {
        Some((base, len)) => (len, collect_v1_dispatch(&dispatch_bps, base, len)),
        None => (0, BTreeMap::new()),
    };
    let v1_registered_total = v1_dispatch.len();

    let mut v1_ext_keys: BTreeSet<u32> = BTreeSet::new();
    v1_ext_keys.extend(v1_dispatch.keys().copied().filter(|&op| (0x400..0x600).contains(&op)));
    v1_ext_keys.extend(v1_calls.keys().copied());

    let v1_ext_ops: Vec<V1ExtOp> = v1_ext_keys
        .into_iter()
        .map(|op| {
            let mined = v1_fn_votes
                .get(&op)
                .and_then(|votes| votes.iter().max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0))))
                .map(|(n, _)| n.strip_prefix("f_").unwrap_or(n).to_owned());
            let name = mined.or_else(|| {
                let s = opcodes::v1_name(op);
                (!s.is_empty()).then(|| s.strip_prefix("f_").unwrap_or(s).to_owned())
            });
            V1ExtOp { op, calls: v1_calls.get(&op).copied().unwrap_or(0), name, handler: v1_dispatch.get(&op).cloned() }
        })
        .collect();

    let mut bp_ext_keys: BTreeSet<u32> = BTreeSet::new();
    bp_ext_keys.extend(bp_regs.keys().copied());
    bp_ext_keys.extend(bp_calls.keys().copied());

    let bp_ext_ops: Vec<BpExtOp> = bp_ext_keys
        .into_iter()
        .map(|op| {
            let (archive, script) = match bp_regs.get(&op) {
                Some((a, s)) => (Some(a.clone()), Some(s.clone())),
                None => (None, None),
            };
            BpExtOp { op, calls: bp_calls.get(&op).copied().unwrap_or(0), script, archive }
        })
        .collect();

    let profile = VmProfile { v1_scripts, bp_scripts, v1_imports, v1_registered_total, v1_table_len, v1_ext_ops, bp_ext_ops, failed_scripts, failed_samples };
    write_cached(data, &profile);
    profile
}
