//! Hxv4 的启动链：exe 资源里的盐、`STARTUP.TJS`（一段 TJS 字节码，调用 `_bootStrap`）、`BOOTSTRAP`（压着的 DLL，
//! 里面有 PARAMS / WARNING / UNIQUE 记录和种子）。全部静态分析：字节码只做常量传播，不执行。
//!
//! 参考 vnlens 的 `vnlens-engine/src/krkrz_hxv4/key.rs`、`key/startup.rs`（MIT）。

use std::collections::{BTreeMap, VecDeque};

use anyhow::{Context, Result, bail, ensure};

use crate::cxdec::valid_params;
use crate::hxv4::{self, Keys};
use crate::io::{Reader, inflate, u16_at, utf16, utf16_bytes};
use crate::keys::native;
use crate::pe::{Id, Image, find_all};
use crate::tjs::compile::{CallArgs, Ins, Konst, Operand};
use crate::tjs2;

/// 校验回编后的 Hxv4 `STARTUP.TJS` 字节码仍包含合法顶层与 `_bootStrap` / `bres://./.../bootstrap` 启动结构。
pub(crate) fn verify_startup_bytecode(bytes: &[u8]) -> Result<()> {
    let s = Startup::parse(bytes)?;
    let _ = s.bootstrap()?;
    let _ = s.argument()?;
    Ok(())
}

/// 从 Hxv4 exe 的 `bres://./` PE 资源中解出的启动脚本字节码与内嵌 bootstrap DLL。
pub(crate) struct BresDecoded {
    pub startup_dir: String,
    pub startup_lang: u16,
    pub salt: Vec<u8>,
    pub startup_tjs: Vec<u8>,
    pub bootstrap_dir: Option<String>,
    pub bootstrap_dll: Option<Vec<u8>>,
}

type DecryptedStartup<'a> = (u16, String, &'a [u8], Vec<u8>, Startup);

/// 从 Hxv4 exe 解出 `RCDATA/STARTUP.TJS`、盐与解析后的启动脚本；不含对应资源返回 `Ok(None)`。
fn decrypt_startup<'a>(image: &Image<'a>) -> Result<Option<DecryptedStartup<'a>>> {
    const RCDATA: Id<'_> = Id::Number(10);
    let Some((startup_lang, startup)) = image.resource_with_lang(RCDATA, Id::Name("STARTUP.TJS")) else {
        return Ok(None);
    };
    let Some(storage) = image.resource(Id::Name("TEXT"), Id::Number(127)) else {
        return Ok(None);
    };
    let raw_path = utf16(storage)?;
    let path = raw_path
        .trim_end_matches('\0')
        .strip_prefix("bres://./")
        .and_then(|p| p.strip_suffix('/'))
        .context(tr!("Hxv4：启动脚本的位置不对", "Hxv4: bad startup storage"))?;
    let (salt, script) = pick_salt(image, startup, path)?;
    let startup_tjs = hxv4::resource(startup, path, salt);
    Ok(Some((startup_lang, path.to_owned(), salt, startup_tjs, script)))
}

/// 解密并解压 `RCDATA/BOOTSTRAP` 内嵌 PE；缺少该资源返回 `Ok(None)`。
fn decrypt_bootstrap(image: &Image<'_>, bdir: &str, salt: &[u8]) -> Result<Option<Vec<u8>>> {
    const RCDATA: Id<'_> = Id::Number(10);
    let Some(boot) = image.resource(RCDATA, Id::Name("BOOTSTRAP")) else {
        return Ok(None);
    };
    let packed = hxv4::resource(boot, bdir, salt);
    let mut r = Reader::new(&packed);
    let (stored, size) = (r.size()?, r.size()?);
    ensure!(stored == r.remaining(), "{}", tr!("Hxv4：BOOTSTRAP 的长度不对", "Hxv4: bad BOOTSTRAP length"));
    Ok(Some(inflate(r.rest(), size)?))
}

/// 解密 Hxv4 exe 内的 `RCDATA/STARTUP.TJS` 与 `RCDATA/BOOTSTRAP`（供虚拟路径直接查看反编译源码与内嵌模块）。
pub(crate) fn decrypt_bres(image: &Image<'_>) -> Option<BresDecoded> {
    let (startup_lang, startup_dir, salt, startup_tjs, script) = decrypt_startup(image).ok()??;
    let (bootstrap_dir, bootstrap_dll) = match script.bootstrap() {
        Ok(bdir) => match decrypt_bootstrap(image, bdir, salt) {
            Ok(Some(dll)) => (Some(bdir.to_owned()), Some(dll)),
            _ => (Some(bdir.to_owned()), None),
        },
        Err(_) => (None, None),
    };
    Some(BresDecoded { startup_dir, startup_lang, salt: salt.to_vec(), startup_tjs, bootstrap_dir, bootstrap_dll })
}

/// `bres://` + `RCDATA/BOOTSTRAP` 恢复出的加密方案：Hxv4 完整密钥，或内嵌于 `BOOTSTRAP` DLL 中的经典 Cxdec 过滤器。
pub enum Recovered {
    Hxv4(Keys),
    Cxdec(Vec<crate::cxdec::Filter>),
}

/// 从 exe 恢复密钥；不是这种保护的是 None。
pub fn recover(image: &Image<'_>) -> Result<Option<Recovered>> {
    const RCDATA: Id<'_> = Id::Number(10);
    if image.resource(RCDATA, Id::Name("BOOTSTRAP")).is_none() {
        return Ok(None);
    }
    let Some((_, _, salt, _, script)) = decrypt_startup(image)? else {
        return Ok(None);
    };
    let Some(module_bytes) = decrypt_bootstrap(image, script.bootstrap()?, salt)? else {
        return Ok(None);
    };
    let module = Image::parse(&module_bytes).context(tr!("Hxv4：BOOTSTRAP 不是 PE", "Hxv4: BOOTSTRAP is not a PE image"))?;
    // 部分作品复用 bres:// + BOOTSTRAP 壳，但 BOOTSTRAP DLL 实际为经典 Cxdec（PARAMS + TABLE，无 WARNING / UNIQUE）。
    let warning_res = record(&module, b"WARNING\0", |v| v.is_ascii() && v.starts_with(b"Warning!"));
    let unique_res = record(&module, b"UNIQUE\0", |v| utf16(v).is_ok_and(|s| s.starts_with('{') && s.ends_with('}')));
    if warning_res.is_err() || unique_res.is_err() {
        let classic = super::records(&module_bytes);
        if !classic.is_empty() {
            return Ok(Some(Recovered::Cxdec(classic)));
        }
    }
    let params = record(&module, b"PARAMS\0", valid_params)?;
    let warning = warning_res?;
    let unique = unique_res?;
    let arg = script.argument()?;
    let domain = media_name(&arg);
    let mut password = utf16_bytes(&arg);
    password.extend(utf16_bytes(&String::from_utf8_lossy(warning)));
    let seeds = native::seeds(&module)?;
    let [seed] = seeds.as_slice() else {
        bail!("{}", trf!("Hxv4：种子找到 {} 个，应当是 1 个", "Hxv4: found {} seeds, expected 1", seeds.len()));
    };
    Keys::derive(params, &password, unique, *seed).map(|k| Some(Recovered::Hxv4(k.with_domain(domain))))
}

/// 从 `_bootStrap` 参数提取 Hxv4 媒体名（`STARTUP.TJS`：`bootstrapPrefix.split(":").count > 1 ? bootstrapPrefix.split(":")[0] : "xp3hnp"`）。
fn media_name(arg: &str) -> &str {
    arg.split_once(':').map(|(h, _)| h).filter(|h| !h.is_empty()).unwrap_or(hxv4::DOMAIN)
}

/// 用 `STARTUP.TJS` 解密校验唯一确认资源的盐：先试严格 x86 定位，找不到唯一有效盐时再试回退候选。
fn pick_salt<'a>(image: &Image<'a>, startup: &[u8], path: &str) -> Result<(&'a [u8], Startup)> {
    let verify = |candidates: Vec<&'a [u8]>| -> Vec<(&'a [u8], Startup)> {
        let mut ok = Vec::new();
        for salt in candidates {
            let plain = hxv4::resource(startup, path, salt);
            if plain.starts_with(b"TJS2100\0")
                && let Ok(script) = Startup::parse(&plain)
            {
                ok.push((salt, script));
            }
        }
        ok
    };
    let strict = native::salts(image);
    let strict_n = strict.len();
    let mut valid = verify(strict);
    let mut fallback_n = 0usize;
    if valid.is_empty() {
        let fallback = native::salts_fallback(image);
        fallback_n = fallback.len();
        valid = verify(fallback);
    }
    if valid.len() == 1
        && let Some(one) = valid.pop()
    {
        return Ok(one);
    }
    if valid.is_empty() {
        bail!(
            "{}",
            trf!(
                "Hxv4：资源的盐校验未通过（严格 {} 处，回退 {} 处，均无法解出有效的 STARTUP.TJS）",
                "Hxv4: no resource salt decrypted a valid STARTUP.TJS ({} strict, {} fallback candidates)",
                strict_n,
                fallback_n
            )
        );
    }
    bail!("{}", trf!("Hxv4：通过校验的资源盐有 {} 处，应当是 1 处", "Hxv4: {} resource salts passed verification, expected 1", valid.len()))
}

/// 模块里的一条记录：名字、u16 长度、内容。
fn record<'a>(image: &Image<'a>, tag: &[u8], valid: impl Fn(&[u8]) -> bool) -> Result<&'a [u8]> {
    let mut found: Vec<&[u8]> = Vec::new();
    for s in &image.sections {
        let data = image.data(s);
        for at in find_all(data, tag) {
            let body = at + tag.len();
            if let Some(n) = u16_at(data, body)
                && let Some(v) = data.get(body + 2..body + 2 + usize::from(n))
                && valid(v)
            {
                found.push(v);
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    let [one] = found.as_slice() else {
        let name = String::from_utf8_lossy(tag).trim_end_matches('\0').to_owned();
        bail!("{}", trf!("Hxv4：{name} 记录找到 {} 条，应当是 1 条", "Hxv4: found {} {name} records, expected 1", found.len()));
    };
    Ok(one)
}

/// 启动脚本：经 [`tjs2::bodies`] 与 [`tjs2::strings`] 解析出的常量字串与顶层指令。
struct Startup {
    strings: Vec<String>,
    ins: Vec<Ins>,
}

impl Startup {
    fn parse(b: &[u8]) -> Result<Self> {
        ensure!(b.starts_with(tjs2::MAGIC), "{}", tr!("不是 TJS 字节码（盐不对？）", "not TJS bytecode (wrong salt?)"));
        let strings = tjs2::strings(b)?;
        let (top, mut bodies) = tjs2::bodies(b)?;
        ensure!(top < bodies.len(), "{}", tr!("TJS 字节码没有顶层对象", "TJS bytecode has no top-level object"));
        let ins = std::mem::take(&mut bodies[top].ins);
        Ok(Self { strings, ins })
    }

    /// `bres://./<这一段>/bootstrap`：模块的解密路径。
    fn bootstrap(&self) -> Result<&str> {
        let mut paths: Vec<&str> = self.strings.iter().filter_map(|s| s.strip_prefix("bres://./")?.strip_suffix("/bootstrap")).collect();
        paths.sort_unstable();
        paths.dedup();
        match paths.as_slice() {
            [p] if !p.is_empty() && !p.contains(['/', '\\']) => Ok(p),
            _ => bail!("{}", tr!("Hxv4：找不到 BOOTSTRAP 的位置", "Hxv4: BOOTSTRAP location not found")),
        }
    }

    /// `_bootStrap(…, 参数, …)` 的第一个参数：沿控制流做常量传播，两路合并时不同的值当作未知。
    fn argument(&self) -> Result<String> {
        type Registers = BTreeMap<i32, String>;
        let mut states: BTreeMap<usize, Registers> = BTreeMap::from([(0, Registers::new())]);
        let mut queue = VecDeque::from([0usize]);
        while let Some(pc) = queue.pop_front() {
            let (Some(ins), Some(before)) = (self.ins.get(pc), states.get(&pc)) else { continue };
            let mut regs = before.clone();
            match (ins.op, ins.args.as_slice()) {
                ("const", [Operand::Reg(dst), Operand::Const(Konst::Str(s))]) => {
                    regs.insert(*dst, s.clone());
                }
                ("const", [Operand::Reg(dst), ..]) => {
                    regs.remove(dst);
                }
                ("cp", [Operand::Reg(dst), Operand::Reg(src)]) => match regs.get(src).cloned() {
                    Some(v) => {
                        regs.insert(*dst, v);
                    }
                    None => {
                        regs.remove(dst);
                    }
                },
                ("ccl", [Operand::Reg(start), Operand::Num(count)]) => {
                    let range = *start..start.saturating_add(*count);
                    regs.retain(|r, _| !range.contains(r));
                }
                ("add", [Operand::Reg(dst), Operand::Reg(rhs)]) => {
                    if let (Some(mut a), Some(b)) = (regs.remove(dst), regs.get(rhs)) {
                        a.push_str(b);
                        regs.insert(*dst, a);
                    }
                }
                (
                    "nop" | "tt" | "tf" | "ceq" | "cdeq" | "clt" | "cgt" | "nf" | "jf" | "jnf" | "jmp" | "spd" | "spde" | "spdeh" | "spi" | "spie" | "spds"
                    | "spis" | "srv" | "ret" | "entry" | "extry" | "throw" | "chgthis" | "addci" | "debugger",
                    _,
                ) => {}
                (_, [Operand::Reg(dst), ..]) => {
                    regs.remove(dst);
                }
                _ => {}
            }
            let mut next = Vec::new();
            if matches!(ins.op, "jf" | "jnf" | "jmp")
                && let Some(Operand::Target(t)) = ins.args.first()
            {
                next.push(*t);
            }
            if !matches!(ins.op, "jmp" | "ret") && pc + 1 < self.ins.len() {
                next.push(pc + 1);
            }
            for to in next.into_iter().filter(|&t| t < self.ins.len()) {
                match states.get_mut(&to) {
                    Some(old) => {
                        let n = old.len();
                        old.retain(|r, v| regs.get(r) == Some(v));
                        if n != old.len() {
                            queue.push_back(to);
                        }
                    }
                    None => {
                        states.insert(to, regs.clone());
                        queue.push_back(to);
                    }
                }
            }
        }
        let collect = |any_receiver: bool| -> Result<Vec<&String>> {
            let mut inputs: Vec<&String> = Vec::new();
            for (&pc, regs) in &states {
                let Some(ins) = self.ins.get(pc) else { continue };
                // calld 对象."_bootStrap"(>=1 个参数)；回退时也认 "bootStrap" 与非全局对象（如 System.bootStrap）。
                if ins.op == "calld"
                    && let [Operand::Reg(_), Operand::Reg(recv), Operand::Const(Konst::Str(name)), Operand::Args(CallArgs::List(argv))] = ins.args.as_slice()
                    && let Some(first) = argv.first()
                    && if any_receiver { matches!(name.as_str(), "_bootStrap" | "bootStrap") } else { *recv == -2 && name == "_bootStrap" }
                {
                    inputs.push(regs.get(first).context(tr!("Hxv4：_bootStrap 的参数不是常量", "Hxv4: the _bootStrap argument is not constant"))?);
                }
            }
            inputs.sort_unstable();
            inputs.dedup();
            Ok(inputs)
        };
        let mut inputs = collect(false)?;
        if inputs.is_empty() {
            inputs = collect(true)?;
        }
        match inputs.as_slice() {
            [one] => Ok((*one).clone()),
            _ => bail!("{}", tr!("Hxv4：找不到 _bootStrap 的参数", "Hxv4: the _bootStrap argument was not found")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_flow_into_the_call() {
        let bin = tjs2::assemble(
            ".tjs2 100\n.top @0\ntoplevel @0 \"startup.tjs\" frame=4\n  const %1, \"xy\"\n  const %2, \"z\"\n  add %1, %2\n  const %3, \"bres://./abc/bootstrap\"\n  calld %0, %-2.\"_bootStrap\"(%1, %2)\n  ret\n",
        )
        .unwrap();
        let s = Startup::parse(&bin).unwrap();
        assert_eq!((s.bootstrap().unwrap(), s.argument().unwrap().as_str()), ("abc", "xyz"));
        // 分支两边不一样：不是常量。
        let branch = tjs2::assemble(
            ".tjs2 100\n.top @0\ntoplevel @0 \"startup.tjs\" frame=4\n  const %1, \"xy\"\n  jf L1\n  const %1, \"z\"\nL1:\n  calld %0, %-2.\"_bootStrap\"(%1, %2)\n  ret\n",
        )
        .unwrap();
        let s = Startup::parse(&branch).unwrap();
        assert!(s.argument().is_err());
        assert!(Startup::parse(b"NOT_TJS2").is_err());
    }

    #[test]
    fn bootstrap_variants_domain_and_fallback_salt_verify() {
        // 非全局接收者 + 1 个参数 + bootStrap 名字。
        let bin = tjs2::assemble(
            ".tjs2 100\n.top @0\ntoplevel @0 \"startup.tjs\" frame=6\n  const %1, \"custom:pass\"\n  const %2, \"bres://./abc/bootstrap\"\n  calld %0, %5.\"bootStrap\"(%1)\n  ret\n",
        )
        .unwrap();
        let s = Startup::parse(&bin).unwrap();
        assert_eq!(s.argument().unwrap(), "custom:pass");
        assert_eq!(media_name("custom:pass"), "custom");
        assert_eq!(media_name("xp3hnp:secret"), "xp3hnp");
        assert_eq!(media_name("secret_only"), hxv4::DOMAIN);
        assert_eq!(media_name(":secret"), hxv4::DOMAIN);

        // 回退盐按 STARTUP.TJS 加密校验唯一筛选（加壳镜像无 .text 引用，有多个对齐候选）。
        let plain_tjs = crate::tjs2::assemble(
            ".tjs2 100\n.top @0\ntoplevel @0 \"startup.tjs\" frame=4\n  const %1, \"myhnp:key\"\n  const %2, \"bres://./mod/bootstrap\"\n  calld %0, %-2.\"_bootStrap\"(%1, %2)\n  ret\n",
        )
        .unwrap();
        let salt: Vec<u8> = (0..0x2000).map(|i| ((i * 13 + 5) & 0xFF) as u8).collect();
        let enc_startup = hxv4::resource(&plain_tjs, "startup.tjs", &salt);
        // 构造无代码段的 PE，含 forcedataxp3\0 锚点（+0x20 对齐位置是真盐，+0x10 处为伪盐）。
        let mut rdata = b"forcedataxp3\0".to_vec();
        rdata.resize(0x20, 0xAA);
        rdata.extend_from_slice(&salt);
        let mut pe = vec![0u8; 0x200];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe[0x44..0x46].copy_from_slice(&crate::pe::X86.to_le_bytes());
        pe[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        pe[0x54..0x56].copy_from_slice(&0xE0u16.to_le_bytes());
        let opt = 0x58;
        pe[opt..opt + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        let sec = opt + 0xE0;
        pe[sec..sec + 6].copy_from_slice(b".rdata");
        pe[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        let rlen = rdata.len().next_multiple_of(0x200) as u32;
        pe[sec + 16..sec + 20].copy_from_slice(&rlen.to_le_bytes());
        pe[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe.resize(0x200 + rlen as usize, 0);
        pe[0x200..0x200 + rdata.len()].copy_from_slice(&rdata);
        let img = Image::parse(&pe).unwrap();
        let (picked, parsed) = pick_salt(&img, &enc_startup, "startup.tjs").unwrap();
        assert_eq!(picked, salt.as_slice());
        assert_eq!(parsed.argument().unwrap(), "myhnp:key");
        assert_eq!(media_name(&parsed.argument().unwrap()), "myhnp");
    }
}
