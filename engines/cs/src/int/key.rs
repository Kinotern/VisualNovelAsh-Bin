//! 名字密钥的来源：引擎 exe 的资源（`V_CODE2` / `KEY_CODE`）、按封包内容签名反推（[`find_key`]），或者用户用 `--name-key` 指定。
//!
//! exe 里有两个自定义资源（原版 cs2.exe `0x4030E0`，类型 / 名字照它的 `FindResourceA`；与 GARbro 相同）：
//!
//! | 类型       | 名字   | 内容                                                                            |
//! |------------|--------|---------------------------------------------------------------------------------|
//! | `KEY_CODE` | `KEY`  | 每字节异或 0xCD 后是 Blowfish 密钥；没有这个资源时密钥是 `windmill`              |
//! | `V_CODE2`  | `DATA` | 用上面的密钥按小端字做 Blowfish 解密（8 字节一块），到第一个 0 为止是口令（CP932） |
//!
//! 口令 → 名字密钥：初值 0xFFFFFFFF，每字节先异或到最高 8 位，左移 8 次（移出 1 时异或 0x04C11DB7），再整体取反。
//!
//! 反推是“踩”：成员内容的固定文件头（`OggS`、`HG-3`…）给出名字的扩展名，于是知道那一行名字后缀解出来是哪几个字母，
//! 也就知道那一行轮换起点模 26。每条约束只放过 1/26 的密钥，取几十条穷举 2³²，剩下的候选再拿全部封包逐个核对
//! （名字都是干净的 CP932、不重名、认得出签名的扩展名全对上），恰好一个通过才认。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use blowfish::BlowfishLE;
use blowfish::cipher::{BlockDecrypt, KeyInit};

use rayon::prelude::*;

use super::{Archive, NameKey, decipher_name_at, marked_encrypted, member_head, name_shift};

/// 早期 MT19937（69069 初始化）由 `seed` 播种后的第一个输出字。
/// 只用到状态的第 0、1、397 个字，直接按 LCG 的跳步公式算出，不必生成整张表。
pub(super) fn first_mt(seed: u32) -> u32 {
    let at = |(mul, add): (u32, u32)| seed.wrapping_mul(mul).wrapping_add(add);
    let pair = (seed & 0x8000_0000) | (at(S2) & 0x7fff_0000) | (at(S3) >> 16);
    let word = (at(S794) & 0xffff_0000) | (at(S795) >> 16);
    temper(word ^ (pair >> 1) ^ ((pair & 1) * 0x9908_b0df))
}

pub(super) fn temper(mut v: u32) -> u32 {
    v ^= v >> 11;
    v ^= (v << 7) & 0x9d2c_5680;
    v ^= (v << 15) & 0xefc6_0000;
    v ^ (v >> 18)
}

/// LCG `x → 69069x + 1` 走 `steps` 步的仿射系数。
const fn lcg(steps: u32) -> (u32, u32) {
    let (mut mul, mut add, mut i) = (1u32, 0u32, 0);
    while i < steps {
        mul = mul.wrapping_mul(69069);
        add = add.wrapping_mul(69069).wrapping_add(1);
        i += 1;
    }
    (mul, add)
}

const S2: (u32, u32) = lcg(2);
const S3: (u32, u32) = lcg(3);
const S794: (u32, u32) = lcg(794);
const S795: (u32, u32) = lcg(795);

/// 口令（`V_CODE2` 解密后的 CP932 字节）→ 名字密钥。
pub fn key_from_vcode(v_code2: &[u8]) -> NameKey {
    let mut key = u32::MAX;
    for &b in v_code2 {
        key ^= u32::from(b) << 24;
        for _ in 0..8 {
            key = (key << 1) ^ ((key >> 31) * 0x04c1_1db7);
        }
        key = !key;
    }
    NameKey(key)
}

/// exe 里的密钥资源和推导的每一步（界面、`info` 显示用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExeKeys {
    /// `KEY_CODE` 资源原样；没有这个资源时为 None（用缺省密钥）。
    pub key_code: Option<Vec<u8>>,
    /// 解 `V_CODE2` 用的 Blowfish 密钥（`KEY_CODE` 逐字节异或 0xCD，或缺省的 `windmill`）。
    pub blowfish: Vec<u8>,
    /// `V_CODE2` 资源原样（密文）。
    pub v_code2: Vec<u8>,
    /// 解出的口令（CP932 字节，到第一个 0 为止）。
    pub passphrase: Vec<u8>,
    /// 口令算出的名字密钥。
    pub name_key: NameKey,
}

/// 读 exe 的 `KEY_CODE` / `V_CODE2` 资源，算出名字密钥；没有 `V_CODE2` 时为 `None`，资源写坏了报错。
pub fn exe_keys(exe: &[u8]) -> Result<Option<ExeKeys>> {
    let Some(v_code2) = resource(exe, "V_CODE2", "DATA")? else { return Ok(None) };
    let v_code2 = v_code2.to_vec();
    ensure!(
        !v_code2.is_empty() && v_code2.len().is_multiple_of(8),
        "{}",
        tr!(
            format!("V_CODE2 资源有 {} 字节，不是 8 的倍数", v_code2.len()),
            format!("the V_CODE2 resource is {} {}, not a multiple of 8", v_code2.len(), vnab_core::log::noun(v_code2.len(), "bytes"))
        )
    );
    let key_code = resource(exe, "KEY_CODE", "KEY")?.map(<[u8]>::to_vec);
    let blowfish: Vec<u8> = match &key_code {
        Some(k) => k.iter().map(|b| b ^ 0xCD).collect(),
        None => b"windmill".to_vec(),
    };
    let cipher = BlowfishLE::new_from_slice(&blowfish).map_err(|e| anyhow::anyhow!("KEY_CODE: {e}"))?;
    let mut code = v_code2.clone();
    for block in code.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(block.into());
    }
    let len = code.iter().position(|&b| b == 0).unwrap_or(code.len());
    code.truncate(len);
    let name_key = key_from_vcode(&code);
    Ok(Some(ExeKeys { key_code, blowfish, v_code2, passphrase: code, name_key }))
}

/// 从 exe 的资源里取名字密钥；没有 `V_CODE2` 资源时为 `None`。
pub fn key_from_exe(exe: &[u8]) -> Result<Option<NameKey>> {
    Ok(exe_keys(exe)?.map(|k| k.name_key))
}

/// 封包种子 → 成员数据的 Blowfish 密钥（4 字节，小端）：早期 MT19937 由种子播种后的第一个输出字。
pub fn data_key(seed: u32) -> u32 {
    first_mt(seed)
}

/// 游戏目录里的 exe，按名字排序。
pub fn game_exes(game_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut exes = Vec::new();
    for e in std::fs::read_dir(game_dir).with_context(|| trf!("无法读取 {}", "Cannot read {}", game_dir.display()))? {
        let p = e.with_context(|| trf!("无法读取 {}", "Cannot read {}", game_dir.display()))?.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) && p.is_file() {
            exes.push(p);
        }
    }
    exes.sort();
    Ok(exes)
}

/// 游戏目录里有 `V_CODE2` 资源的 exe 和它的密钥，按名字排序。读不了的 exe 报错。
pub fn game_keys(game_dir: &Path) -> Result<Vec<(PathBuf, ExeKeys)>> {
    let mut out = Vec::new();
    for p in game_exes(game_dir)? {
        let b = crate::fsx::read(&p)?;
        if let Some(k) = exe_keys(&b).with_context(|| p.display().to_string())? {
            out.push((p, k));
        }
    }
    Ok(out)
}

/// Optional fallback only: bounded, non-recursive-link scan below the game.
/// These executables are never run and their keys must match the archives.
pub(super) fn backup_exes(root: &Path) -> Result<Vec<PathBuf>> {
    let mut pending = vec![(root.to_path_buf(), 0)];
    let mut out = Vec::new();
    let mut directories = 0;
    while let Some((dir, depth)) = pending.pop() {
        directories += 1;
        ensure!(directories <= 256, "too many key-search directories; pass --name-key");
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() && depth < 2 {
                pending.push((path, depth + 1));
            } else if depth > 0 && kind.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
                out.push(path);
                ensure!(out.len() <= 64, "too many key-search executables; pass --name-key");
            }
        }
    }
    out.sort();
    Ok(out)
}

pub(super) fn verified_exe_key(archives: &[&[u8]], candidates: Vec<(PathBuf, NameKey)>) -> Result<Option<(NameKey, KeySource)>> {
    let mut tried = std::collections::HashSet::new();
    let mut fits = Vec::new();
    for (path, key) in candidates {
        if tried.insert(key.0) && verify_key(archives, key).is_ok() {
            fits.push((key, KeySource::Exe(path)));
        }
    }
    ensure!(fits.len() <= 1, "several executable keys match the archives; pass --name-key");
    Ok(fits.pop())
}

/// 用户用 `--name-key` 指定的密钥（按游戏目录）。
static GIVEN: Mutex<BTreeMap<PathBuf, NameKey>> = Mutex::new(BTreeMap::new());

/// 指定一个游戏目录的名字密钥：之后这个目录的 [`game_key`] 就是它。
pub fn set_game_key(game_dir: &Path, key: NameKey) {
    GIVEN.lock().unwrap_or_else(PoisonError::into_inner).insert(game_dir.to_path_buf(), key);
}

/// 文件名密钥是从哪来的。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// 用户用 `--name-key` 指定。
    Given,
    /// 这个 exe 的 `V_CODE2` 资源。
    Exe(PathBuf),
    /// exe 里没有（或几个 exe 不一致且都不匹配封包），按封包内容签名反推（[`find_key`]）。
    Found,
}

/// exe（包括备用候选）和封包的（路径、大小、修改时间）：没变就不重算。
type Stamp = Vec<(PathBuf, u64, Option<std::time::SystemTime>)>;

/// 游戏目录的名字密钥，见 [`game_key_source`]。
pub fn game_key(game_dir: &Path) -> Result<Option<NameKey>> {
    Ok(game_key_source(game_dir)?.map(|(k, _)| k))
}

const KEY_CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("cs", vnab_core::cache::kind::INDEX);
const KEY_CACHE_MAGIC: &[u8; 8] = b"VNABCSK1";

fn encode_cached_key(v: &Option<(NameKey, KeySource)>) -> Vec<u8> {
    let mut out = Vec::new();
    match v {
        None => out.push(0),
        Some((NameKey(k), KeySource::Exe(p))) => {
            out.push(1);
            out.extend(k.to_le_bytes());
            let s = p.to_string_lossy();
            let b = s.as_bytes();
            out.extend((b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        Some((NameKey(k), KeySource::Found | KeySource::Given)) => {
            out.push(2);
            out.extend(k.to_le_bytes());
        }
    }
    out
}

fn decode_cached_key(raw: &[u8]) -> Option<Option<(NameKey, KeySource)>> {
    match raw.first().copied()? {
        0 if raw.len() == 1 => Some(None),
        1 => {
            let k = u32::from_le_bytes(raw.get(1..5)?.try_into().ok()?);
            let len = u32::from_le_bytes(raw.get(5..9)?.try_into().ok()?) as usize;
            let p = std::str::from_utf8(raw.get(9..9 + len)?).ok()?;
            if raw.len() != 9 + len {
                return None;
            }
            Some(Some((NameKey(k), KeySource::Exe(PathBuf::from(p)))))
        }
        2 if raw.len() == 5 => {
            let k = u32::from_le_bytes(raw.get(1..5)?.try_into().ok()?);
            Some(Some((NameKey(k), KeySource::Found)))
        }
        _ => None,
    }
}

/// 游戏目录的名字密钥和来源：
/// 1. 用户指定的；
/// 2. exe 的 `V_CODE2` 资源：几个 exe 一致就用它；不一致时拿全部封包核对（[`verify_key`]），恰好一个匹配才用；
/// 3. 根目录没有密钥：有限查找子目录 EXE，必须先验证全部加密封包；
/// 4. 仍没有匹配：按封包内容签名反推（[`find_key`]），唯一才认。
///
/// 没有加密封包时是 `None`（用不着）；踩不出来报错，说明用 `--name-key` 指定。
pub fn game_key_source(game_dir: &Path) -> Result<Option<(NameKey, KeySource)>> {
    type Cached = (Stamp, Option<(NameKey, KeySource)>);
    static CACHE: Mutex<BTreeMap<PathBuf, Cached>> = Mutex::new(BTreeMap::new());
    if let Some(k) = GIVEN.lock().unwrap_or_else(PoisonError::into_inner).get(game_dir) {
        return Ok(Some((*k, KeySource::Given)));
    }
    let exes = game_exes(game_dir)?;
    let ints = crate::game::archives(game_dir)?;
    // Keep the normal installed-game cache fast: do not reread complete PE
    // files on every member preview when the winning root EXE is unchanged.
    let root_stamp: Stamp = exes
        .iter()
        .chain(&ints)
        .map(|p| {
            let m = std::fs::metadata(p).with_context(|| p.display().to_string())?;
            Ok((p.clone(), m.len(), m.modified().ok()))
        })
        .collect::<Result<_>>()?;
    if let Some((stamp, Some((key, KeySource::Exe(path))))) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(game_dir)
        && path.parent() == Some(game_dir)
        && *stamp == root_stamp
    {
        return Ok(Some((*key, KeySource::Exe(path.clone()))));
    }
    let keys = game_keys(game_dir)?;
    let backups = if keys.is_empty() && !ints.is_empty() { backup_exes(game_dir)? } else { Vec::new() };
    let mut stamp: Stamp = Vec::new();
    let mut disk_stamp = vnab_core::cache::Stamp::new("index/cs/key", 2);
    disk_stamp.module();
    disk_stamp.path(&game_dir.canonicalize().unwrap_or_else(|_| game_dir.to_path_buf()));
    for p in exes.iter().chain(&ints).chain(&backups) {
        let m = std::fs::metadata(p).with_context(|| p.display().to_string())?;
        stamp.push((p.clone(), m.len(), m.modified().ok()));
        disk_stamp.file(p);
    }
    if let Some((s, k)) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(game_dir)
        && *s == stamp
    {
        return Ok(k.clone());
    }
    let cache_key = disk_stamp.finish_hex();
    if let Some(found) = vnab_core::cache::read_bytes(KEY_CACHE_NS, &cache_key, KEY_CACHE_MAGIC).and_then(|b| decode_cached_key(&b)) {
        CACHE.lock().unwrap_or_else(PoisonError::into_inner).insert(game_dir.to_path_buf(), (stamp, found.clone()));
        return Ok(found);
    }
    let found = resolve(&ints, keys, &backups)?;
    let _ = vnab_core::cache::write_bytes_for(KEY_CACHE_NS, &cache_key, KEY_CACHE_MAGIC, &encode_cached_key(&found), game_dir);
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).insert(game_dir.to_path_buf(), (stamp, found.clone()));
    Ok(found)
}

fn resolve(ints: &[PathBuf], keys: Vec<(PathBuf, ExeKeys)>, backups: &[PathBuf]) -> Result<Option<(NameKey, KeySource)>> {
    if let Some((p, first)) = keys.first()
        && keys.iter().all(|(_, k)| k.name_key == first.name_key)
    {
        return Ok(Some((first.name_key, KeySource::Exe(p.clone()))));
    }
    // 只用成员名加密的封包（明文的、索引坏了的与名字密钥无关；坏了的打开时自己报错）。
    let maps = map_all(ints)?;
    let slices: Vec<&[u8]> = maps.iter().map(|m| &m[..]).filter(|b| marked_encrypted(b)).collect();
    if slices.is_empty() {
        return Ok(None);
    }
    if keys.is_empty() {
        // Backups may be unrelated or malformed. Only accept a key after
        // checking every encrypted archive; optional bad PEs are not fatal.
        let candidates = backups
            .iter()
            .filter_map(|p| {
                if std::fs::metadata(p).ok()?.len() > 64 * 1024 * 1024 {
                    return None;
                }
                let bytes = std::fs::read(p).ok()?;
                let key = key_from_exe(&bytes).ok().flatten()?;
                Some((p.clone(), key))
            })
            .collect();
        if let Some(found) = verified_exe_key(&slices, candidates)? {
            return Ok(Some(found));
        }
        return Ok(Some((find_key(&slices)?, KeySource::Found)));
    }
    // 几个 exe 的密钥不同：拿封包核对，恰好一个对得上才用；都对不上再反推。
    let mut fits: Vec<(PathBuf, NameKey)> = Vec::new();
    let mut tried: Vec<String> = Vec::new();
    for (p, k) in &keys {
        if fits.iter().any(|(_, f)| *f == k.name_key) {
            continue;
        }
        match verify_key(&slices, k.name_key) {
            Ok(()) => fits.push((p.clone(), k.name_key)),
            Err(e) => tried.push(format!("{} 0x{:08X}: {e:#}", crate::game::file_name(p), k.name_key.0)),
        }
    }
    match fits.as_slice() {
        [(p, k)] => Ok(Some((*k, KeySource::Exe(p.clone())))),
        [] => find_key(&slices).map(|k| Some((k, KeySource::Found))).with_context(|| {
            trf!("几个 exe 的文件名密钥都不匹配封包（{}）", "none of the executables' name keys matches the archives ({})", tried.join(tr!("；", "; ")))
        }),
        many => bail!(
            "{}",
            trf!(
                "几个 exe 的文件名密钥不同，且都匹配封包（{}），用 --name-key 指定",
                "the executables have different name keys that all match the archives ({}); pass --name-key",
                many.iter().map(|(p, k)| format!("{} 0x{:08X}", crate::game::file_name(p), k.0)).collect::<Vec<_>>().join(tr!("、", ", "))
            )
        ),
    }
}

/// 只读映射游戏目录里的封包（反推、核对只碰索引和各成员开头几个字节）。
pub fn map_all(ints: &[PathBuf]) -> Result<Vec<memmap2::Mmap>> {
    ints.iter()
        .map(|p| {
            let f = std::fs::File::open(p).with_context(|| trf!("无法打开 {}", "Cannot open {}", p.display()))?;
            // SAFETY：只读映射游戏目录里的封包，本程序不改它。
            unsafe { memmap2::Mmap::map(&f) }.with_context(|| trf!("映射 {} 失败", "Failed to map {}", p.display()))
        })
        .collect()
}

/// PE 资源里类型名是 `kind`、资源名是 `name` 的数据；没有是 None，不是 PE 也是 None，结构坏了报错。
/// 有几种语言时报错（引擎由系统按语言挑，这里不挑）。
fn resource<'a>(exe: &'a [u8], kind: &str, name: &str) -> Result<Option<&'a [u8]>> {
    let Some(pe) = PeResources::parse(exe)? else { return Ok(None) };
    let Some(t) = pe.child(pe.base, &Id::Name(kind))? else { return Ok(None) };
    let t = t.1.with_context(|| trf!("资源 {kind} 不是目录", "resource {kind} is not a directory"))?;
    let Some(n) = pe.child(t, &Id::Name(name))? else { return Ok(None) };
    let n = n.1.with_context(|| trf!("资源 {kind}/{name} 不是目录", "resource {kind}/{name} is not a directory"))?;
    let langs = pe.entries(n)?;
    let [(_, off)] = langs.as_slice() else {
        bail!(
            "{}",
            tr!(
                format!("资源 {kind}/{name} 有 {} 种语言", langs.len()),
                format!("resource {kind}/{name} has {} {}", langs.len(), vnab_core::log::noun(langs.len(), "languages"))
            )
        )
    };
    pe.data(*off).map(Some).with_context(|| trf!("资源 {kind}/{name}", "resource {kind}/{name}"))
}

/// exe 的文件版本（RT_VERSION 资源里的 VS_FIXEDFILEINFO）和那个资源的语言编号；没有版本资源是 None。
pub fn exe_version(exe: &[u8]) -> Result<Option<(String, u32)>> {
    const RT_VERSION: u32 = 16;
    let Some(pe) = PeResources::parse(exe)? else { return Ok(None) };
    let Some((_, Some(t))) = pe.child(pe.base, &Id::Number(RT_VERSION))? else { return Ok(None) };
    let mut found: Vec<(String, u32)> = Vec::new();
    for (_, n) in pe.entries(t)? {
        let Some(dir) = pe.sub(n) else { continue };
        for (lang, leaf) in pe.entries(dir)? {
            // VS_VERSIONINFO：u16 长度、u16 值长、u16 类型、"VS_VERSION_INFO\0"（UTF-16）、对齐到 4、VS_FIXEDFILEINFO。
            let d = pe.data(leaf)?;
            let u = |o: usize| d.get(o..o + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
            ensure!(u(0x28) == Some(0xFEEF_04BD), "{}", tr!("版本资源没有 VS_FIXEDFILEINFO", "the version resource has no VS_FIXEDFILEINFO"));
            let (ms, ls) = u(0x30).zip(u(0x34)).context(tr!("版本资源不完整", "truncated version resource"))?;
            found.push((format!("{}.{}.{}.{}", ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF), lang));
        }
    }
    if found.len() > 1 {
        let list: Vec<String> = found.iter().map(|(v, lang)| format!("{v} · 0x{lang:04X}")).collect();
        let list = list.join(tr!("，", ", "));
        bail!("{}", trf!("exe 里有几个版本资源：{list}", "several version resources in the exe: {list}"));
    }
    Ok(found.pop())
}

enum Id<'a> {
    Name(&'a str),
    Number(u32),
}

/// PE 文件的资源目录。
struct PeResources<'a> {
    b: &'a [u8],
    base: usize,
    /// (虚拟大小, 虚拟地址, 文件里的大小, 文件位置)
    sections: Vec<(u32, u32, u32, u32)>,
}

impl<'a> PeResources<'a> {
    fn u16(&self, at: usize) -> Result<u16> {
        crate::io::u16_at(self.b, at).context(tr!("PE 结构不完整", "truncated PE structure"))
    }

    fn u32(&self, at: usize) -> Result<u32> {
        crate::io::u32_at(self.b, at).context(tr!("PE 结构不完整", "truncated PE structure"))
    }

    fn file(&self, rva: u32) -> Result<usize> {
        self.sections
            .iter()
            .find(|s| rva >= s.1 && rva - s.1 < s.2)
            .and_then(|s| (rva - s.1).checked_add(s.3))
            .map(|off| off as usize)
            .with_context(|| trf!("资源地址 0x{rva:X} 不在任何节里", "resource address 0x{rva:X} is in no section"))
    }

    /// 不是 PE、没有资源目录是 None。
    fn parse(b: &'a [u8]) -> Result<Option<Self>> {
        if !b.starts_with(b"MZ") {
            return Ok(None);
        }
        let mut s = Self { b, base: 0, sections: Vec::new() };
        let pe = s.u32(0x3c)? as usize;
        if b.get(pe..pe + 4) != Some(b"PE\0\0") {
            return Ok(None);
        }
        let coff = pe + 4;
        let opt = coff + 20;
        let dirs = opt + if s.u16(opt)? == 0x20b { 112 } else { 96 };
        let res_rva = s.u32(dirs + 16)?;
        let table = opt + s.u16(coff + 16)? as usize;
        for i in 0..s.u16(coff + 2)? as usize {
            let o = table + i * 40;
            let sec = (s.u32(o + 8)?, s.u32(o + 12)?, s.u32(o + 16)?, s.u32(o + 20)?);
            s.sections.push(sec);
        }
        if res_rva == 0 {
            return Ok(None);
        }
        s.base = s.file(res_rva)?;
        Ok(Some(s))
    }

    /// 目录项：(名字或编号, 偏移；最高位 = 子目录)。
    fn entries(&self, dir: usize) -> Result<Vec<(u32, u32)>> {
        let n = self.u16(dir + 12)? as usize + self.u16(dir + 14)? as usize;
        (0..n).map(|i| Ok((self.u32(dir + 16 + i * 8)?, self.u32(dir + 20 + i * 8)?))).collect()
    }

    /// 子目录的文件位置。
    fn sub(&self, off: u32) -> Option<usize> {
        (off & 0x8000_0000 != 0).then(|| self.base + (off & 0x7fff_ffff) as usize)
    }

    /// 目录里的一项：(偏移, 是子目录时的文件位置)。
    fn child(&self, dir: usize, id: &Id) -> Result<Option<(u32, Option<usize>)>> {
        for (name, off) in self.entries(dir)? {
            let hit = match id {
                Id::Number(n) => name == *n,
                Id::Name(want) => {
                    name & 0x8000_0000 != 0 && {
                        let at = self.base + (name & 0x7fff_ffff) as usize;
                        let len = self.u16(at)? as usize;
                        let units = (0..len).map(|i| self.u16(at + 2 + i * 2)).collect::<Result<Vec<u16>>>()?;
                        String::from_utf16(&units).is_ok_and(|s| s.eq_ignore_ascii_case(want))
                    }
                }
            };
            if hit {
                return Ok(Some((off, self.sub(off))));
            }
        }
        Ok(None)
    }

    /// 叶子的数据。
    fn data(&self, off: u32) -> Result<&'a [u8]> {
        ensure!(off & 0x8000_0000 == 0, "{}", tr!("资源数据是目录", "the resource data is a directory"));
        let at = self.base + off as usize;
        let start = self.file(self.u32(at)?)?;
        self.b.get(start..start + self.u32(at + 4)? as usize).context(tr!("资源数据超出文件", "the resource data is outside the file"))
    }
}

// ---- 反推：没有 exe 密钥（或几个 exe 的密钥不同）时，按封包内容签名在 2³² 里踩 ----

/// 成员内容签名（各资源类型固定的文件头）→ 名字的扩展名可以是哪些。认不出是 None。
pub(super) fn signature_exts(head: &[u8], size: u32) -> Exts {
    const SIGNATURES: &[(&[u8], &[&str])] = &[
        (b"KIF\0", &["int"]),
        (b"CatScene", &["cst"]),
        (b"KCS\0", &["kcs"]),
        (b"FES\0", &["fes"]),
        (b"ANM\0", &["anm"]),
        (b"KX2\0", &["kx2"]),
        (b"KCDB", &["qdb"]),
        (b"HG-2", &["hg2"]),
        (b"HG-3", &["hg3"]),
        (b"OggS", &["ogg"]),
        (b"\0\0\x01\xba", &["mpg", "mpeg"]),
        (b"\x89PNG\r\n\x1a\n", &["png"]),
        (b"\xff\xd8\xff", &["jpg", "jpeg"]),
        (b"GIF8", &["gif"]),
        (b"<?xml", &["xml"]),
        (b"\xef\xbb\xbf<?xml", &["xml"]),
    ];
    if head.starts_with(b"BM") && crate::io::u32_at(head, 2) == Some(size) {
        return Some(&["bmp"]);
    }
    if head.starts_with(b"RIFF") {
        return match head.get(8..12) {
            Some(b"WAVE") => Some(&["wav"]),
            Some(b"AVI ") => Some(&["avi"]),
            _ => None,
        };
    }
    SIGNATURES.iter().find(|(sig, _)| head.starts_with(sig)).map(|&(_, exts)| exts)
}

/// 一条约束：第 `row` 行的轮换起点模 26 等于 `shift26`（扩展名的字母解出来要匹配签名，大小写不论）。
#[derive(Clone, Copy)]
struct Constraint {
    row: u32,
    shift26: u32,
}

impl Constraint {
    #[inline]
    fn holds(self, key: u32) -> bool {
        name_shift(first_mt(key.wrapping_add(self.row))) as u32 % 26 == self.shift26
    }
}

/// 至少要几条约束：每条只放过 1/26 的密钥，10 条后 2³² 里平均剩不到 1 个错的；剩下的再逐个拿全部封包核对。
const MIN_CONSTRAINTS: usize = 10;
const MAX_CONSTRAINTS: usize = 40;
/// 满足约束的候选超过这么多就不往下核对，报错。
const MAX_CANDIDATES: usize = 64;

/// 内容签名允许的扩展名（认不出签名是 None）。
type Exts = Option<&'static [&'static str]>;

/// 一个加密封包的各行：(行号, 密文名, 内容签名允许的扩展名)。
struct Sealed {
    rows: Vec<(u32, Vec<u8>, Exts)>,
}

fn sealed(bytes: &[u8]) -> Result<Option<Sealed>> {
    let arc = Archive::sealed(bytes)?;
    if !arc.encrypted() {
        return Ok(None);
    }
    let mut rows = Vec::with_capacity(arc.entries.len());
    for (i, e) in arc.entries.iter().enumerate() {
        let head = member_head(bytes, e, arc.cipher.as_ref())?;
        rows.push((arc.row(i) as u32, e.raw_name.clone(), signature_exts(&head, e.size)));
    }
    Ok(Some(Sealed { rows }))
}

fn sealed_all(archives: &[&[u8]]) -> Result<Vec<Sealed>> {
    Ok(archives.iter().map(|b| sealed(b)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
}

/// 从加密封包的内容反推名字密钥（传同一游戏的全部封包）：签名认得出的成员给出扩展名，于是知道那一行轮换起点模 26；
/// 取几十条约束穷举 2³²（AVX2 + 多线程，约半秒），满足的每个候选再拿全部封包核对（同 [`verify_key`]）。
/// 恰好一个通过才认；没有、或不止一个都报错。
pub fn find_key(archives: &[&[u8]]) -> Result<NameKey> {
    let sealed = sealed_all(archives)?;
    ensure!(!sealed.is_empty(), "{}", tr!("没有加密的封包，不需要文件名密钥", "no encrypted archive; no name key is needed"));
    let constraints = collect(&sealed);
    ensure!(
        constraints.len() >= MIN_CONSTRAINTS,
        "{}",
        tr!(
            format!("认得出内容签名、能当约束的成员只有 {} 个（至少要 {MIN_CONSTRAINTS} 个），反推不出文件名密钥，用 --name-key 指定", constraints.len()),
            format!(
                "only {} {} {} a known content signature usable as a constraint (need {MIN_CONSTRAINTS}); cannot recover the name key, pass --name-key",
                constraints.len(),
                vnab_core::log::noun(constraints.len(), "members"),
                vnab_core::log::verb(constraints.len(), "has", "have")
            )
        )
    );
    let chunks = 1u64 << 12;
    let per = (1u64 << 32) / chunks;
    let candidates: Vec<u32> = (0..chunks).into_par_iter().flat_map_iter(|c| scan(&constraints, c * per, (c + 1) * per)).collect();
    ensure!(
        candidates.len() <= MAX_CANDIDATES,
        "{}",
        tr!(
            format!("满足内容签名的密钥有 {} 个，约束不够，用 --name-key 指定", candidates.len()),
            format!(
                "{} {} {} the content signatures; not enough constraints, pass --name-key",
                candidates.len(),
                vnab_core::log::noun(candidates.len(), "keys"),
                vnab_core::log::verb(candidates.len(), "fits", "fit")
            )
        )
    );
    let mut passed = Vec::new();
    let mut failed = Vec::new();
    for &k in &candidates {
        match verify_sealed(&sealed, NameKey(k)) {
            Ok(()) => passed.push(k),
            Err(e) => failed.push(format!("0x{k:08X}: {e:#}")),
        }
    }
    match passed.as_slice() {
        [k] => Ok(NameKey(*k)),
        [] => {
            let tail = if failed.is_empty() { String::new() } else { format!(": {}", failed.join("; ")) };
            bail!(
                "{}",
                tr!(
                    format!("按内容签名反推不出文件名密钥（候选 {} 个，核对都不通过{tail}），用 --name-key 指定", candidates.len()),
                    format!(
                        "cannot recover the name key from the content signatures ({} {}, none passes the check{tail}); pass --name-key",
                        candidates.len(),
                        vnab_core::log::noun(candidates.len(), "candidates")
                    )
                )
            )
        }
        many => bail!(
            "{}",
            tr!(
                format!(
                    "有 {} 个文件名密钥都匹配全部封包（{}），用 --name-key 指定",
                    many.len(),
                    many.iter().map(|k| format!("0x{k:08X}")).collect::<Vec<_>>().join("、")
                ),
                format!(
                    "{} {} all match every archive ({}); pass --name-key",
                    many.len(),
                    vnab_core::log::noun(many.len(), "name keys"),
                    many.iter().map(|k| format!("0x{k:08X}")).collect::<Vec<_>>().join(", ")
                )
            )
        ),
    }
}

/// 拿全部加密封包核对一个名字密钥：每个成员名都解得成干净的 CP932、同一封包里不重名（不分大小写），
/// 认得出内容签名的成员名里都带着那个扩展名（不分大小写；`a.cst.svn-base` 这样的副本也算带着）。不通过报错，说是哪个成员。
pub fn verify_key(archives: &[&[u8]], key: NameKey) -> Result<()> {
    verify_sealed(&sealed_all(archives)?, key)
}

fn verify_sealed(sealed: &[Sealed], NameKey(key): NameKey) -> Result<()> {
    for (a, s) in sealed.iter().enumerate() {
        let mut seen = std::collections::HashSet::new();
        for (row, raw, exts) in &s.rows {
            let mut name = raw.clone();
            decipher_name_at(&mut name, name_shift(first_mt(key.wrapping_add(*row))), 0);
            let shown = || crate::text::decode(&name, crate::text::ENGINE);
            ensure!(
                vnab_core::encoding::clean(&name, crate::text::ENGINE),
                "{}",
                trf!("第 {a} 个加密封包第 {row} 行的名字不是干净的 CP932：{}", "encrypted archive #{a} row {row}: the name is not clean CP932: {}", shown())
            );
            ensure!(seen.insert(name.to_ascii_lowercase()), "{}", trf!("第 {a} 个加密封包里重名：{}", "encrypted archive #{a}: duplicate name {}", shown()));
            if let Some(exts) = exts {
                // 文件名部分（最后一个 `\` 之后）第一个点后面的各段：`a.cst` 是 cst，副本 `a.cst.svn-base` 是 cst、svn-base。
                let file = name.rsplit(|&b| b == b'\\').next().unwrap_or_default();
                let suffixes: Vec<Vec<u8>> = file.split(|&b| b == b'.').skip(1).map(<[u8]>::to_ascii_lowercase).collect();
                ensure!(
                    exts.iter().any(|e| suffixes.iter().any(|x| x == e.as_bytes())),
                    "{}",
                    trf!("第 {a} 个加密封包第 {row} 行 {} 的内容是 .{}", "encrypted archive #{a} row {row}: {} holds .{} content", shown(), exts.join("/."))
                );
            }
        }
    }
    Ok(())
}

fn collect(sealed: &[Sealed]) -> Vec<Constraint> {
    let mut out = Vec::new();
    // 每个封包至多取一部分，让约束分散在不同封包、不同行。
    let per_archive = (MAX_CONSTRAINTS / 4).max(1);
    for s in sealed {
        let mut taken = 0;
        for (row, raw, exts) in &s.rows {
            if taken == per_archive || out.len() == MAX_CONSTRAINTS {
                break;
            }
            // 有别名的（jpg / jpeg）不当约束：长度不定。
            let Some([ext]) = exts else { continue };
            if let Some(c) = constrain(raw, ext, *row) {
                out.push(c);
                taken += 1;
            }
        }
    }
    out
}

fn constrain(raw: &[u8], ext: &str, row: u32) -> Option<Constraint> {
    let dot = raw.iter().rposition(|&b| b == b'.')?;
    let suffix = &raw[dot + 1..];
    if suffix.len() != ext.len() {
        return None;
    }
    let decoded = |shift: u32| {
        let mut s = suffix.to_vec();
        decipher_name_at(&mut s, shift as usize, dot + 1);
        s
    };
    let shift26 = (0..26).find(|&s| decoded(s).eq_ignore_ascii_case(ext.as_bytes()))?;
    Some(Constraint { row, shift26 })
}

#[inline]
fn check(constraints: &[Constraint], key: u32) -> bool {
    constraints.iter().all(|c| c.holds(key))
}

fn scan(constraints: &[Constraint], start: u64, end: u64) -> Vec<u32> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 support was just verified at runtime via is_x86_feature_detected!.
        return unsafe { simd::scan(constraints, start, end) };
    }
    scan_scalar(constraints, start, end)
}

fn scan_scalar(constraints: &[Constraint], start: u64, end: u64) -> Vec<u32> {
    (start..end).map(|k| k as u32).filter(|&k| check(constraints, k)).collect()
}

/// 8 路并行算第一条约束的轮换起点模 26，过了再逐条标量检查。
#[cfg(target_arch = "x86_64")]
mod simd {
    use std::arch::x86_64::*;

    use super::*;

    #[target_feature(enable = "avx2")]
    fn at(seed: __m256i, (mul, add): (u32, u32)) -> __m256i {
        _mm256_add_epi32(_mm256_mullo_epi32(seed, _mm256_set1_epi32(mul as i32)), _mm256_set1_epi32(add as i32))
    }

    #[target_feature(enable = "avx2")]
    fn first_words(seed: __m256i) -> __m256i {
        let pair = _mm256_or_si256(
            _mm256_and_si256(seed, _mm256_set1_epi32(i32::MIN)),
            _mm256_or_si256(_mm256_and_si256(at(seed, S2), _mm256_set1_epi32(0x7fff_0000)), _mm256_srli_epi32::<16>(at(seed, S3))),
        );
        let word = _mm256_or_si256(_mm256_and_si256(at(seed, S794), _mm256_set1_epi32(0xffff_0000u32 as i32)), _mm256_srli_epi32::<16>(at(seed, S795)));
        let odd = _mm256_sub_epi32(_mm256_setzero_si256(), _mm256_and_si256(pair, _mm256_set1_epi32(1)));
        let mut v = _mm256_xor_si256(_mm256_xor_si256(word, _mm256_srli_epi32::<1>(pair)), _mm256_and_si256(odd, _mm256_set1_epi32(0x9908_b0dfu32 as i32)));
        v = _mm256_xor_si256(v, _mm256_srli_epi32::<11>(v));
        v = _mm256_xor_si256(v, _mm256_and_si256(_mm256_slli_epi32::<7>(v), _mm256_set1_epi32(0x9d2c_5680u32 as i32)));
        v = _mm256_xor_si256(v, _mm256_and_si256(_mm256_slli_epi32::<15>(v), _mm256_set1_epi32(0xefc6_0000u32 as i32)));
        _mm256_xor_si256(v, _mm256_srli_epi32::<18>(v))
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn scan(constraints: &[Constraint], start: u64, end: u64) -> Vec<u32> {
        let first = constraints[0];
        let mut out = Vec::new();
        let mut base = start;
        let mut seeds = _mm256_add_epi32(_mm256_set1_epi32((start as u32).wrapping_add(first.row) as i32), _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7));
        let want = _mm256_set1_epi32(first.shift26 as i32);
        while base + 8 <= end {
            // 四个字节求和取低 8 位，再模 26（8 位数 x 的 x/26 = (79x) >> 11）。
            let words = first_words(seeds);
            let pairs = _mm256_maddubs_epi16(words, _mm256_set1_epi8(1));
            let sums = _mm256_and_si256(_mm256_madd_epi16(pairs, _mm256_set1_epi16(1)), _mm256_set1_epi32(255));
            let q = _mm256_srli_epi32::<11>(_mm256_mullo_epi32(sums, _mm256_set1_epi32(79)));
            let rem = _mm256_sub_epi32(sums, _mm256_mullo_epi32(q, _mm256_set1_epi32(26)));
            let mut lanes = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(rem, want))) as u32;
            while lanes != 0 {
                let key = (base + u64::from(lanes.trailing_zeros())) as u32;
                lanes &= lanes - 1;
                if check(constraints, key) {
                    out.push(key);
                }
            }
            base += 8;
            seeds = _mm256_add_epi32(seeds, _mm256_set1_epi32(8));
        }
        out.extend(scan_scalar(constraints, base, end));
        out
    }
}
