//! 游戏目录里的引擎 exe：从它的字节里取工具要用的、编译时写死的东西。
//!
//! | 取什么 | 怎么取 | 依据 |
//! |---|---|---|
//! | 是不是引擎 exe | 同时有 `EAGLS.INI` 和 `OverFlowStackSubRoutinePointer` | 配置文件名、解释器 `{` 嵌套溢出的报错（逆向笔记 §2.1） |
//! | 索引密钥、数据密钥 | exe 里以 0 结尾的明文 `1qaz…^[]`、`EAGLS_SYSTEM` | 存档 / 索引函数 `strcpy` 的源串、脚本 / GR 解密函数用的串（引擎固定串） |
//! | 双字节首字节的上限 | 首字节判断函数 `cmp al,81h / jb / cmp al,XX / jbe` 里的 XX | g3 0x401870；原版是 0xA0，汉化补丁改成 0xFE |
//! | 说话人行的名字能不能带 `,数` | 说话人行取名字时的分隔符表 `push 0 / push ',' / push '=' / push LF / push CR` 有没有 | g1 0x426680 内（仅 g1 一代有） |
//! | 正文的写法是哪一代 | 排正文的函数按单字节字符查跳转表：`add r32,-22h / cmp r32,3Dh`（从 `"` 起，old：原样段 `"…"`）或 `add r32,-28h / cmp r32,37h`（从 `(` 起，g2 以后：原样段 `<…>`） | old 0x40B9C7（另 0x42F87C 取字符串操作数）、g3 0x40A60E |
//! | 启动脚本 | 以 0 结尾的明文 `IniScriptPri.dat` | 引擎启动时装载的写死脚本名（old 0x423040） |
//!
//! 取不到（没有引擎 exe、密钥串不在 exe 里、首字节判断函数找不到或不止一处）就报错。密钥可以由使用者用
//! `--index-key` / `--data-key` 给出。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::cache::{self, Stamp};

use crate::crypt::Keys;

const EXE_CACHE_NS: cache::Scope<'static> = cache::Scope::engine("eagls", cache::kind::INDEX);
const EXE_CACHE_MAGIC: &[u8; 16] = b"VNAB_EAGLS_EXE1\0";

/// 引擎 exe 的标记（见模块说明）。
pub const MARKERS: [&[u8]; 2] = [b"EAGLS.INI", b"OverFlowStackSubRoutinePointer"];

/// 引擎写死的两个密钥串。
pub const INDEX_KEY: &[u8] = b"1qaz2wsx3edc4rfv5tgb6yhn7ujm8ik,9ol.0p;/-@:^[]";
pub const DATA_KEY: &[u8] = b"EAGLS_SYSTEM";

/// 一个引擎 exe 里取出的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exe {
    pub name: String,
    /// 双字节首字节：0x81..=lead_hi 和 0xE0..=0xFC。
    pub lead_hi: u8,
    /// 说话人行的名字后面可以有 `,整数`（g1）。
    pub comma_speaker: bool,
    /// exe 里有引擎的两个密钥串。
    pub has_keys: bool,
    /// 正文的写法（见模块说明）；排正文的函数没认出来（一处都没有或不止一处）是 `None`。
    pub text_form: Option<crate::port_text::Form>,
    /// exe 里有引擎写死的启动脚本名 [`START_SCRIPT`]。
    pub has_start: bool,
}

/// 引擎启动时装载的脚本（exe 里写死的名字）。
pub const START_SCRIPT: &str = "IniScriptPri.dat";

/// 排正文的函数里按 `(` 之后的字节分派的那两条指令：`add r32, imm8`（83 C0+r）、`cmp r32, imm8`（83 F8+r），同一个寄存器。
fn text_form(bytes: &[u8]) -> Option<crate::port_text::Form> {
    use crate::port_text::Form;
    let mut hits = Vec::new();
    for w in bytes.windows(6) {
        if w[0] == 0x83 && w[1] & 0xF8 == 0xC0 && w[3] == 0x83 && w[4] == 0xF8 | (w[1] & 7) {
            match (w[2], w[5]) {
                (0xDE, 0x3D) => hits.push(Form::Old),
                (0xD8, 0x37) => hits.push(Form::New),
                _ => {}
            }
        }
    }
    // old 的取字符串操作数的函数（0x42F830）也按 `"`..`_` 分派，所以 old 的 exe 里有两处、都是 old 的写法。
    match hits.as_slice() {
        [Form::New] => Some(Form::New),
        [Form::Old, rest @ ..] if rest.iter().all(|f| *f == Form::Old) => Some(Form::Old),
        _ => None,
    }
}

impl Exe {
    /// 这个 exe 认不认 `b` 当双字节首字节。
    pub fn lead(&self, b: u8) -> bool {
        (0x81..=self.lead_hi).contains(&b) || (0xE0..=0xFC).contains(&b)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || hay.len() < needle.len() {
        return 0;
    }
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

fn has_cstr(hay: &[u8], s: &[u8]) -> bool {
    let mut z = s.to_vec();
    z.push(0);
    find(hay, &z) > 0
}

/// exe 里以 0 结尾、长度至少 `min` 的可打印 ASCII 串（试密钥的候选）。
pub fn strings(exe: &[u8], min: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in exe.iter().enumerate() {
        if !(0x20..0x7F).contains(&b) {
            if b == 0 && i - start >= min {
                out.push(&exe[start..i]);
            }
            start = i + 1;
        }
    }
    out
}

/// 是不是引擎 exe。
pub fn is_engine(bytes: &[u8]) -> bool {
    bytes.starts_with(b"MZ") && MARKERS.iter().all(|m| find(bytes, m) > 0)
}

/// 从 exe 的字节里取。`name` 用于报错。
pub fn read(name: &str, bytes: &[u8]) -> Result<Exe> {
    // cmp al,81h; jb short; cmp al,XX; jbe short
    let mut leads = Vec::new();
    for (i, w) in bytes.windows(7).enumerate() {
        if w[0] == 0x3C && w[1] == 0x81 && w[2] == 0x72 && w[4] == 0x3C && w[6] == 0x76 {
            leads.push((i, w[5]));
        }
    }
    let lead_hi = match leads.as_slice() {
        [(_, hi)] => *hi,
        [] => bail!("{}", trf!("{name} 里找不到引擎判断双字节首字节的函数", "the engine's lead-byte test is not found in {name}")),
        many => bail!(
            "{}",
            trf!(
                "{name} 里判断双字节首字节的代码不止一处（{}），不知道引擎用哪个",
                "{name} has more than one lead-byte test ({}); cannot tell which the engine uses",
                many.iter().map(|(i, _)| format!("0x{i:X}")).collect::<Vec<_>>().join(", ")
            )
        ),
    };
    let comma_speaker = find(bytes, &[0x6A, 0x00, 0x6A, 0x2C, 0x6A, 0x3D, 0x6A, 0x0A, 0x6A, 0x0D]) > 0;
    let has_keys = has_cstr(bytes, INDEX_KEY) && has_cstr(bytes, DATA_KEY);
    Ok(Exe { name: name.to_owned(), lead_hi, comma_speaker, has_keys, text_form: text_form(bytes), has_start: has_cstr(bytes, START_SCRIPT.as_bytes()) })
}

/// 游戏目录（只看这一层）里的引擎 exe。目录读不了报错。
pub fn engine_exes(root: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut out = Vec::new();
    for p in list_exe_paths(root)? {
        let bytes = std::fs::read(&p).with_context(|| trf!("无法读取 {}", "cannot read {}", p.display()))?;
        if is_engine(&bytes) {
            out.push((p, bytes));
        }
    }
    Ok(out)
}

/// 密钥是怎么来的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// 引擎 exe 里有这两个串。
    Exe(Vec<String>),
    /// exe 里没有原样的串，在 exe 的字符串里试出来的（用封包核对、唯一）。
    Found(Vec<String>),
    /// 命令行给的。
    Given,
}

impl KeySource {
    pub fn describe(&self) -> String {
        match self {
            KeySource::Exe(list) => trf!("{} 里的明文串", "plain strings in {}", list.join(tr!("，", ", "))),
            KeySource::Found(list) => trf!(
                "在 {} 的字符串里试出来，用封包核对过，唯一",
                "found among the strings of {}, checked against the archives, unique",
                list.join(tr!("，", ", "))
            ),
            KeySource::Given => tr!("命令行给的 --index-key 和 --data-key", "given on the command line: --index-key and --data-key").to_owned(),
        }
    }
}

/// 游戏的引擎：各 exe 的情况、密钥、说话人写法。
#[derive(Debug, Clone)]
pub struct Profile {
    pub exes: Vec<Exe>,
    pub keys: Keys,
    pub key_source: KeySource,
    pub comma_speaker: bool,
}

fn encode_exes_cache(exes: &[Exe]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(exes.len() as u32).to_le_bytes());
    for e in exes {
        let nb = e.name.as_bytes();
        out.extend_from_slice(&(nb.len() as u32).to_le_bytes());
        out.extend_from_slice(nb);
        out.push(e.lead_hi);
        out.push(u8::from(e.comma_speaker));
        out.push(u8::from(e.has_keys));
        out.push(match e.text_form {
            None => 0,
            Some(crate::port_text::Form::Old) => 1,
            Some(crate::port_text::Form::New) => 2,
        });
        out.push(u8::from(e.has_start));
    }
    out
}

fn decode_exes_cache(bytes: &[u8]) -> Option<Vec<Exe>> {
    if bytes.len() < 4 {
        return None;
    }
    let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let mut pos = 4usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 4 > bytes.len() {
            return None;
        }
        let nlen = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        pos += 4;
        if pos + nlen + 5 > bytes.len() {
            return None;
        }
        let name = std::str::from_utf8(&bytes[pos..pos + nlen]).ok()?.to_owned();
        pos += nlen;
        let lead_hi = bytes[pos];
        let comma_speaker = bytes[pos + 1] != 0;
        let has_keys = bytes[pos + 2] != 0;
        let text_form = match bytes[pos + 3] {
            0 => None,
            1 => Some(crate::port_text::Form::Old),
            2 => Some(crate::port_text::Form::New),
            _ => return None,
        };
        let has_start = bytes[pos + 4] != 0;
        pos += 5;
        out.push(Exe { name, lead_hi, comma_speaker, has_keys, text_form, has_start });
    }
    if pos != bytes.len() {
        return None;
    }
    Some(out)
}

fn list_exe_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let rd = std::fs::read_dir(root).with_context(|| trf!("无法读取目录 {}", "cannot read the folder {}", root.display()))?;
    for e in rd {
        let p = e.with_context(|| root.display().to_string())?.path();
        if p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

impl Profile {
    /// 读游戏目录里的引擎 exe（结果按 exe 指纹缓存至 `engine/eagls/index`）。`given` 是命令行给的密钥（两个都给了才用）。
    /// exe 里没有引擎原样的密钥串时，把 exe 里的字符串逐个当密钥试：`check_index` 核对索引密钥，`check_data` 核对数据密钥；
    /// 各自唯一才认，否则报错。
    pub fn load(root: &Path, given: Option<Keys>, check_index: &dyn Fn(&[u8]) -> bool, check_data: &dyn Fn(&[u8], &[u8]) -> bool) -> Result<Self> {
        let exe_paths = list_exe_paths(root)?;
        let mut stamp = Stamp::for_scope(EXE_CACHE_NS, 1);
        let mut can_cache = stamp.module();
        stamp.path(root).u64(exe_paths.len() as u64);
        for p in &exe_paths {
            if !stamp.file(p) {
                can_cache = false;
            }
        }
        let cache_key = stamp.finish_hex();

        let mut loaded_raw: Option<Vec<(PathBuf, Vec<u8>)>> = None;
        let exes = if can_cache
            && let Some(cached) = cache::read_bytes(EXE_CACHE_NS, &cache_key, EXE_CACHE_MAGIC)
            && let Some(exes) = decode_exes_cache(&cached)
        {
            exes
        } else {
            let found = engine_exes(root)?;
            let mut exes = Vec::with_capacity(found.len());
            for (p, bytes) in &found {
                exes.push(read(&crate::game::file_name(p), bytes)?);
            }
            if can_cache && !exes.is_empty() {
                let _ = cache::write_bytes_for(EXE_CACHE_NS, &cache_key, EXE_CACHE_MAGIC, &encode_exes_cache(&exes), root);
            }
            loaded_raw = Some(found);
            exes
        };

        ensure!(
            !exes.is_empty(),
            "{}",
            trf!(
                "{} 里没有引擎 exe（同时含 EAGLS.INI 和 OverFlowStackSubRoutinePointer 的 .exe）：说话人写法、首字节范围都要从它取",
                "no engine executable in {} (an .exe containing both EAGLS.INI and OverFlowStackSubRoutinePointer): the speaker syntax and lead-byte range come from it",
                root.display()
            )
        );
        let comma = exes[0].comma_speaker;
        if exes.iter().any(|e| e.comma_speaker != comma) {
            bail!(
                "{}",
                trf!(
                    "几个引擎 exe 的说话人写法不同（{}），不知道游戏用哪个；把不用的 exe 移出游戏目录",
                    "the engine executables disagree on the speaker syntax ({}); move the unused one out of the game folder",
                    exes.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ")
                )
            );
        }
        let (keys, key_source) = match given {
            Some(k) => {
                ensure!(!k.index.is_empty() && !k.data.is_empty(), "{}", tr!("密钥不能是空的", "keys must not be empty"));
                (k, KeySource::Given)
            }
            None if exes.iter().all(|e| e.has_keys) => (Keys::default(), KeySource::Exe(exes.iter().map(|e| e.name.clone()).collect())),
            None => {
                let found = match loaded_raw {
                    Some(f) => f,
                    None => engine_exes(root)?,
                };
                let mut cands: Vec<&[u8]> = found.iter().flat_map(|(_, b)| strings(b, 4)).collect();
                cands.sort();
                cands.dedup();
                let unique = |what: &str, hits: Vec<&[u8]>| -> Result<Vec<u8>> {
                    match hits.as_slice() {
                        [one] => Ok(one.to_vec()),
                        [] => bail!(
                            "{}",
                            trf!(
                                "exe 里没有引擎原样的密钥串，exe 的字符串里也没有能当{what}的：用 --index-key 和 --data-key 给出",
                                "the exe lacks the engine's key strings and none of its strings works as the {what}: pass --index-key and --data-key"
                            )
                        ),
                        many => bail!(
                            "{}",
                            trf!(
                                "exe 的字符串里有 {} 个都能当{what}（{}），无法区分：用 --index-key 和 --data-key 给出",
                                "{} strings of the exe work as the {what} ({}); pass --index-key and --data-key",
                                many.len(),
                                many.iter().take(5).map(|s| String::from_utf8_lossy(s).into_owned()).collect::<Vec<_>>().join(", ")
                            )
                        ),
                    }
                };
                let index = unique(tr!("索引密钥", "index key"), cands.iter().copied().filter(|k| check_index(k)).collect())?;
                let data = unique(tr!("数据密钥", "data key"), cands.iter().copied().filter(|k| check_data(&index, k)).collect())?;
                (Keys { index, data }, KeySource::Found(exes.iter().map(|e| e.name.clone()).collect()))
            }
        };
        Ok(Self { exes, keys, key_source, comma_speaker: comma })
    }
}

/// 测试用：一个最小的“引擎 exe”（标记、密钥、首字节函数，`comma` 时带 g1 的分隔符表）。
#[cfg(test)]
pub fn fake(lead_hi: u8, comma: bool) -> Vec<u8> {
    let mut b = b"MZ\0\0EAGLS.INI\0OverFlowStackSubRoutinePointer\0".to_vec();
    b.extend_from_slice(INDEX_KEY);
    b.push(0);
    b.extend_from_slice(DATA_KEY);
    b.push(0);
    b.extend_from_slice(&[0x3C, 0x81, 0x72, 0x04, 0x3C, lead_hi, 0x76, 0x06]);
    b.extend_from_slice(b"IniScriptPri.dat\0");
    // g3 的 add ecx,-28h / cmp ecx,37h。
    b.extend_from_slice(&[0x83, 0xC1, 0xD8, 0x83, 0xF9, 0x37]);
    if comma {
        b.extend_from_slice(&[0x6A, 0x00, 0x6A, 0x2C, 0x6A, 0x3D, 0x6A, 0x0A, 0x6A, 0x0D]);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fake_and_rejects_broken() {
        let e = read("a.exe", &fake(0xA0, true)).unwrap();
        assert_eq!((e.lead_hi, e.comma_speaker, e.has_keys, e.has_start), (0xA0, true, true, true));
        assert_eq!(e.text_form, Some(crate::port_text::Form::New));
        // old 的写法（add eax,-22h / cmp eax,3Dh）；两种都有、一种都没有：认不出。
        let old = [0x83, 0xC0, 0xDE, 0x83, 0xF8, 0x3D];
        assert_eq!(text_form(&old), Some(crate::port_text::Form::Old));
        assert_eq!(text_form(&[&old[..], &[0x83, 0xC1, 0xD8, 0x83, 0xF9, 0x37]].concat()), None);
        assert_eq!(text_form(&[&old[..], &old[..]].concat()), Some(crate::port_text::Form::Old));
        let new = [0x83, 0xC1, 0xD8, 0x83, 0xF9, 0x37];
        assert_eq!(text_form(&[&new[..], &new[..]].concat()), None);
        assert_eq!(text_form(&[0x83, 0xC0, 0xDE, 0x83, 0xF9, 0x3D]), None, "寄存器不同");
        assert_eq!(text_form(b"MZ"), None);
        assert!(e.lead(0x9F) && !e.lead(0xA1) && e.lead(0xFC));
        assert!(!read("b.exe", &fake(0xFE, false)).unwrap().comma_speaker);
        let mut two = fake(0xA0, false);
        two.extend_from_slice(&[0x3C, 0x81, 0x72, 0x01, 0x3C, 0xFE, 0x76]);
        assert!(read("c.exe", &two).is_err());
        assert!(read("d.exe", b"MZ nothing").is_err());
        assert!(is_engine(&fake(0xA0, false)) && !is_engine(b"MZ EAGLS.INI"));
    }

    #[test]
    fn profile_needs_an_engine_exe_and_its_keys() {
        let t = crate::samples::TempDir::new("exe");
        std::fs::create_dir_all(&t.0).unwrap();
        assert!(Profile::load(&t.0, None, &|_| false, &|_, _| false).is_err());
        let mut no_keys = fake(0xA0, false);
        let at = no_keys.windows(DATA_KEY.len()).position(|w| w == DATA_KEY).unwrap();
        no_keys[at] = b'X';
        std::fs::write(t.0.join("g.exe"), &no_keys).unwrap();
        let e = format!("{:#}", Profile::load(&t.0, None, &|_| false, &|_, _| false).unwrap_err());
        assert!(e.contains("--data-key"), "{e}");
        let p = Profile::load(&t.0, Some(Keys { index: b"i".to_vec(), data: b"d".to_vec() }), &|_| false, &|_, _| false).unwrap();
        assert_eq!(p.key_source, KeySource::Given);
        // exe 里没有原样的串：在字符串里试，用核对函数认出唯一的那个；几个都对上也报错。
        let p = Profile::load(&t.0, None, &|k| k == INDEX_KEY, &|i, k| i == INDEX_KEY && k == b"XAGLS_SYSTEM").unwrap();
        assert_eq!((p.keys.index.as_slice(), p.keys.data.as_slice()), (INDEX_KEY, &b"XAGLS_SYSTEM"[..]));
        assert!(matches!(p.key_source, KeySource::Found(_)));
        assert!(Profile::load(&t.0, None, &|k| k == INDEX_KEY, &|_, k| k.len() > 3).is_err());
        std::fs::write(t.0.join("g.exe"), fake(0xA0, false)).unwrap();
        std::fs::write(t.0.join("h.exe"), fake(0xFE, true)).unwrap();
        assert!(Profile::load(&t.0, None, &|_| false, &|_, _| false).is_err(), "说话人写法不一致");
        std::fs::write(t.0.join("h.exe"), fake(0xFE, false)).unwrap();
        let p = Profile::load(&t.0, None, &|_| false, &|_, _| false).unwrap();
        assert_eq!(p.exes.iter().map(|e| e.lead_hi).collect::<Vec<_>>(), [0xA0, 0xFE]);
    }

    /// 样本：每个游戏都读得出（密钥在 exe 里、首字节函数正好一处），只有 g1 一代带 `,数` 的说话人写法。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_profiles() {
        for g in crate::samples::games() {
            let p = Profile::load(&g, None, &|_| false, &|_, _| false).unwrap_or_else(|e| panic!("{}: {e:#}", g.display()));
            println!(
                "{}: {:?} comma={}",
                g.display(),
                p.exes.iter().map(|e| (&e.name, e.lead_hi, e.text_form, e.has_start)).collect::<Vec<_>>(),
                p.comma_speaker
            );
            assert!(p.exes.iter().all(|e| e.text_form.is_some() && e.has_start), "{}", g.display());
        }
    }
}
