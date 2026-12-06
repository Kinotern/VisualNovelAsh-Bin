//! params.dat 二进制读写。读和写按同一张版本表走，任何字段都不靠“原始字节拼接”。

use anyhow::{Context, Result, bail};

use super::*;
use crate::io::{Reader, Writer, utf16, utf16_bytes};
use crate::text::{self, Codepage};

const DEMO_MAGIC: &[u8] = b"[Demo3.0]";

/// 旧版（v02～v04）字符串的编码。v05+ 是 UTF-16，不受影响。
#[derive(Debug, Clone, Copy)]
pub struct LegacyCp {
    /// 画面上显示的文字：标题、副标题、品牌、版权、默认人名。
    pub text: Codepage,
    /// 文件名、资源名、场景标签等标识符（要和封包 / 脚本里的名字匹配，一般保持 cp932）。
    pub names: Codepage,
}

impl From<Codepage> for LegacyCp {
    fn from(text: Codepage) -> Self {
        Self { text, names: Codepage::Cp932 }
    }
}

/// 解析 params.dat。
pub fn read(bytes: &[u8], cp: impl Into<LegacyCp>) -> Result<Params> {
    Ok(read_inner(bytes, cp.into(), false)?.0)
}

/// 解析 params.dat，并同时返回按 `cp` 读时解不出的字节数（v05+ 是 UTF-16，为 0）。
pub fn read_with_bad(bytes: &[u8], cp: impl Into<LegacyCp>) -> Result<(Params, usize)> {
    read_inner(bytes, cp.into(), false)
}

fn read_inner(bytes: &[u8], cp: LegacyCp, skip_key: bool) -> Result<(Params, usize)> {
    let mut r = Reader::new(bytes);
    let header = read_header(&mut r)?;
    let v = Version::from_header(&header)?;
    let mut ctx = Ctx { v, cp, bad: Default::default(), skip_key };
    let system = ctx.system(&mut r).with_context(|| trf!("GameSystem 解析失败（0x{:X} 附近）", "Failed to parse GameSystem (near 0x{:X})", r.pos()))?;
    let pattern = ctx.pattern(&mut r).with_context(|| trf!("Pattern 解析失败（0x{:X} 附近）", "Failed to parse Pattern (near 0x{:X})", r.pos()))?;
    let label_xor_key = if v.legacy() { r.u8()? } else { 0 };
    let scene_labels =
        ctx.labels(&mut r, label_xor_key).with_context(|| trf!("SceneLabel 解析失败（0x{:X} 附近）", "Failed to parse SceneLabel (near 0x{:X})", r.pos()))?;
    if !r.is_end() {
        let left = r.remaining();
        bail!(
            "{}",
            tr!(
                format!("SceneLabel 之后还有 {left} 字节没有解析（0x{:X}）", r.pos()),
                format!(
                    "{left} {} {} after SceneLabel (0x{:X})",
                    vnab_core::log::noun(left, "unparsed bytes"),
                    vnab_core::log::verb(left, "remains", "remain"),
                    r.pos()
                )
            )
        );
    }
    let bad = ctx.bad.get();
    Ok((Params { header, system, pattern, label_xor_key, scene_labels }, bad))
}

/// 只读 params.dat 文件头与版本号（不解析正文）。
pub fn header_version(bytes: &[u8]) -> Result<(String, Version)> {
    let mut r = Reader::new(bytes);
    let header = read_header(&mut r)?;
    let v = Version::from_header(&header)?;
    Ok((header, v))
}

/// 按 `cp` 读时解不出的字节数（v05+ 是 UTF-16，为 0）。
pub fn undecodable(bytes: &[u8], cp: impl Into<LegacyCp>) -> Result<usize> {
    let mut r = Reader::new(bytes);
    let v = Version::from_header(&read_header(&mut r)?)?;
    if !v.legacy() {
        return Ok(0);
    }
    let mut ctx = Ctx { v, cp: cp.into(), bad: Default::default(), skip_key: true };
    ctx.system(&mut r)?;
    ctx.pattern(&mut r)?;
    let xor = r.u8()?;
    ctx.labels(&mut r, xor)?;
    Ok(ctx.bad.get())
}

/// 试旧版（v02～v04）字符串的编码：[`crate::text::CANDIDATES`] 里每个字节都解得开的；只有一个就是它，几个解出的
/// 内容完全一样（例如全是 ASCII）取第一个，否则报错让用户指定。v05 起是 UTF-16，为 None。
pub fn probe_text(bytes: &[u8]) -> Result<Option<Codepage>> {
    let mut r = Reader::new(bytes);
    if !Version::from_header(&read_header(&mut r)?)?.legacy() {
        return Ok(None);
    }
    let mut fits = Vec::new();
    for cp in crate::text::CANDIDATES {
        let (p, bad) = read_inner(bytes, cp.into(), true)?;
        if bad == 0 {
            fits.push((cp, p));
        }
    }
    match fits.as_slice() {
        [(cp, _)] => Ok(Some(*cp)),
        [(cp, first), rest @ ..] if rest.iter().all(|(_, p)| p == first) => Ok(Some(*cp)),
        _ => bail!(
            "{}",
            trf!(
                "params.dat 的文字用 {} 试，{}，用 --encoding 指定",
                "tried {} on the text of params.dat: {}; give it with --encoding",
                crate::text::CANDIDATES.map(|c| c.name()).join(tr!("、", ", ")),
                if fits.is_empty() { tr!("都解不开", "none decodes") } else { tr!("几种都解得开", "several decode") }
            )
        ),
    }
}

/// 旧版（v02～v04）换编码写回：把导出时按 `from` 写成转义的重码转成字符，以便按 `to` 重新编码；解不出的原字节报错。
/// v05+ 为 UTF-16，不作处理。
pub fn recode_legacy(params: &mut Params, from: super::toml_io::Recorded, to: LegacyCp) -> Result<()> {
    if !params.version()?.legacy() {
        return Ok(());
    }
    let rec = |s: &mut String, src: Codepage, dst: Codepage| -> Result<()> {
        if src != dst {
            *s = text::recode(s, src, dst)?;
        }
        Ok(())
    };
    if let Some(src) = from.text.filter(|&c| c != to.text) {
        let g = &mut params.system;
        for s in [&mut g.title, &mut g.append_title, &mut g.brand, &mut g.copyright, &mut g.given_name, &mut g.family_name] {
            rec(s, src, to.text)?;
        }
    }
    if let Some(src) = from.names.filter(|&c| c != to.names) {
        let g = &mut params.system;
        for i in &mut g.install {
            rec(&mut i.file, src, to.names)?;
            rec(&mut i.media, src, to.names)?;
        }
        for set in g.voices.iter_mut().chain(&mut g.sound_groups) {
            rec(&mut set.name, src, to.names)?;
            for s in set.primary.iter_mut().chain(&mut set.secondary) {
                rec(s, src, to.names)?;
            }
        }
        for b in &mut g.byte_groups {
            rec(&mut b.name, src, to.names)?;
        }
        for item in &mut params.pattern.items {
            rec(&mut item.name, src, to.names)?;
            if let Some(files) = &mut item.files {
                for f in files {
                    rec(f, src, to.names)?;
                }
            }
        }
        for grp in params.pattern.groups.iter_mut().chain(&mut params.pattern.groups2) {
            rec(&mut grp.name, src, to.names)?;
        }
        for lbl in &mut params.scene_labels {
            rec(&mut lbl.name, src, to.names)?;
        }
    }
    Ok(())
}

pub fn write(params: &Params, cp: impl Into<LegacyCp>) -> Result<Vec<u8>> {
    let cp = cp.into();
    let v = params.version()?;
    let ctx = Ctx { v, cp, bad: Default::default(), skip_key: false };
    let mut w = Writer::new();
    w.bytes(params.header.as_bytes());
    ctx.write_system(&mut w, &params.system).context(tr!("写 GameSystem 失败", "Failed to write GameSystem"))?;
    ctx.write_pattern(&mut w, &params.pattern).context(tr!("写 Pattern 失败", "Failed to write Pattern"))?;
    if v.legacy() {
        w.u8(params.label_xor_key);
    }
    ctx.write_labels(&mut w, &params.scene_labels, params.label_xor_key).context(tr!("写 SceneLabel 失败", "Failed to write SceneLabel"))?;
    Ok(w.finish())
}

/// `[SCR-PARAMS]vNN`，v05 后面可以有 `.N`（v05.1～v05.8）。v03～v05 后面紧跟的 `01 00` / `00 00` 是 GameSystem 的版本标记，
/// v02 后面直接是画面宽度；带 `.N` 的只有 v05，所以别的版本后面的 `.` 是数据。
fn read_header(r: &mut Reader<'_>) -> Result<String> {
    const PREFIX: &[u8] = b"[SCR-PARAMS]v";
    if r.take(PREFIX.len()).ok() != Some(PREFIX) {
        bail!("{}", trf!("不是 params.dat（文件头不是 [SCR-PARAMS]）", "Not a params.dat (header is not [SCR-PARAMS])"));
    }
    let mut header = String::from_utf8_lossy(PREFIX).into_owned();
    let major = r.take(2)?;
    header.push_str(&String::from_utf8_lossy(major));
    if major == b"05"
        && let [b'.', d, ..] = r.rest()
    {
        header.push('.');
        header.push(char::from(*d));
        r.take(2)?;
    }
    Ok(header)
}

struct Ctx {
    v: Version,
    cp: LegacyCp,
    /// 按指定编码解不出的字节数。
    bad: std::cell::Cell<usize>,
    /// 探测编码时跳过拷贝大块 LINK 密钥字节。
    skip_key: bool,
}

// ---------------------------------------------------------------- 基础类型

fn s16(r: &mut Reader<'_>) -> Result<String> {
    let n = usize::from(r.u16()?);
    utf16(r.take(n)?)
}

fn put_s16(w: &mut Writer, s: &str) -> Result<()> {
    let b = utf16_bytes(s);
    w.len_u16(b.len(), &trf!("字符串“{s}”的字节数", "byte count of string \"{s}\""))?;
    w.bytes(&b);
    Ok(())
}

/// v02～v04 短字符串：`u8 字节数 + 字节`，可选按密钥异或。返回原始字节。
fn legacy_raw(r: &mut Reader<'_>, xor: Option<u8>) -> Result<Vec<u8>> {
    let n = usize::from(r.u8()?);
    let mut b = r.take(n)?.to_vec();
    if let Some(k) = xor {
        b.iter_mut().for_each(|x| *x ^= k);
    }
    Ok(b)
}

fn put_legacy_str(w: &mut Writer, s: &str, xor: Option<u8>, cp: Codepage) -> Result<()> {
    let mut b = text::encode(s, cp).with_context(|| trf!("字符串“{s}”", "string \"{s}\""))?;
    if let Some(k) = xor {
        b.iter_mut().for_each(|x| *x ^= k);
    }
    w.len_u8(b.len(), &trf!("字符串“{s}”的字节数", "byte count of string \"{s}\""))?;
    w.bytes(&b);
    Ok(())
}

fn typed(r: &mut Reader<'_>, tag: u32) -> Result<()> {
    let at = r.pos();
    let got = r.u32()?;
    if got != tag {
        bail!("{}", trf!("0x{at:X} 处的类型标记是 {got}，应为 {tag}", "Type tag at 0x{at:X} is {got}, expected {tag}"));
    }
    Ok(())
}

fn typed_str(r: &mut Reader<'_>) -> Result<String> {
    typed(r, 0)?;
    s16(r)
}

fn typed_int(r: &mut Reader<'_>) -> Result<u32> {
    typed(r, 1)?;
    r.u32()
}

fn put_typed_str(w: &mut Writer, s: &str) -> Result<()> {
    w.u32(0);
    put_s16(w, s)
}

fn put_typed_int(w: &mut Writer, v: u32) {
    w.u32(1);
    w.u32(v);
}

fn list<T>(r: &mut Reader<'_>, n: usize, mut f: impl FnMut(&mut Reader<'_>) -> Result<T>) -> Result<Vec<T>> {
    let mut out = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        out.push(f(r)?);
    }
    Ok(out)
}

fn u32s(r: &mut Reader<'_>, n: usize) -> Result<Vec<u32>> {
    list(r, n, |r| r.u32())
}

// ---------------------------------------------------------------- GameSystem

impl Ctx {
    /// 版本 ≥ `n`（乘 10 记法）。
    fn at_least(&self, n: u8) -> bool {
        self.v.0 >= n
    }

    /// 本版本的标识符字符串：v05+ 为 UTF-16，旧版按 `cp.names`（可带 XOR）。
    fn str(&self, r: &mut Reader<'_>, xor: Option<u8>) -> Result<String> {
        if self.v.legacy() { Ok(self.decode(&legacy_raw(r, xor)?, self.cp.names)) } else { s16(r) }
    }

    fn decode(&self, raw: &[u8], cp: Codepage) -> String {
        self.bad.set(self.bad.get() + text::undecodable(raw, cp));
        text::decode(raw, cp)
    }

    fn put_str(&self, w: &mut Writer, s: &str, xor: Option<u8>) -> Result<()> {
        if self.v.legacy() { put_legacy_str(w, s, xor, self.cp.names) } else { put_s16(w, s) }
    }

    /// 显示文字（标题、品牌、版权、默认人名）：旧版按 `cp.text`。
    fn title_str(&self, r: &mut Reader<'_>) -> Result<String> {
        if self.v.legacy() { Ok(self.decode(&legacy_raw(r, None)?, self.cp.text)) } else { s16(r) }
    }

    fn put_title_str(&self, w: &mut Writer, s: &str) -> Result<()> {
        if self.v.legacy() { put_legacy_str(w, s, None, self.cp.text) } else { put_s16(w, s) }
    }

    fn str_list8(&self, r: &mut Reader<'_>, xor: Option<u8>) -> Result<Vec<String>> {
        let n = usize::from(r.u8()?);
        list(r, n, |r| self.str(r, xor))
    }

    fn put_str_list8(&self, w: &mut Writer, items: &[String], xor: Option<u8>) -> Result<()> {
        w.len_u8(items.len(), tr!("字符串列表长度", "string list length"))?;
        items.iter().try_for_each(|s| self.put_str(w, s, xor))
    }

    fn system(&mut self, r: &mut Reader<'_>) -> Result<GameSystem> {
        let v = self.v.0;
        let mut g = GameSystem { version_marker: if v == 20 { 0 } else { r.u16()? }, width: r.u32()?, height: r.u32()?, ..Default::default() };
        let n = usize::from(r.u8()?);
        g.startup = r.take(n)?.to_vec();
        g.title = self.title_str(r)?;
        g.append_title = self.title_str(r)?;
        g.brand = self.title_str(r)?;
        if v == 20 {
            g.copyright = self.title_str(r)?;
        }
        g.name_mode = r.u8()?;
        g.given_name = self.title_str(r)?;
        g.family_name = self.title_str(r)?;
        let n = usize::from(r.u8()?);
        g.install = list(r, n, |r| Ok(Install { file: self.str(r, None)?, media: self.str(r, None)? }))?;
        let slot_count = match v {
            20 => 0,
            ..=51 => 3,
            _ => 4,
        };
        g.slots = u32s(r, slot_count)?;
        if v <= 51 {
            self.old_sound_tables(r, &mut g)?;
            g.key = self.key(r)?;
            if v == 51 {
                self.strings_places(r, &mut g)?;
            }
            return Ok(g);
        }
        if self.at_least(55) {
            g.name_selection = r.u8()?;
        }
        let mut present = [false; 3];
        for (slot, p) in [&mut g.setting1, &mut g.setting2, &mut g.setting3].into_iter().zip(&mut present) {
            *p = match r.u8()? {
                0 => false,
                1 => true,
                other => bail!("{}", trf!("设置树的存在标记是 {other}（应为 0 / 1）", "settings tree presence flag is {other} (expected 0 / 1)")),
            };
            *slot = if *p { Some(setting_tag(r, 0)?) } else { None };
        }
        g.settings_present = Some(present);
        if self.at_least(53) {
            let n = r.count_u32(12)?;
            g.triples = list(r, n, |r| Ok([r.u32()?, r.u32()?, r.u32()?]))?;
        }
        g.key = self.key(r)?;
        let n = usize::from(r.u8()?);
        g.demos = list(r, n, |r| Ok(Demo { name: s16(r)?, commands: demo(r)? }))?;
        self.strings_places(r, &mut g)?;
        if !self.at_least(53) {
            return Ok(g);
        }
        if self.at_least(54) {
            g.nested_name = s16(r)?;
            let n = r.count_u32(4)?;
            g.nested = list(r, n, |r| {
                let k = r.count_u32(2)?;
                list(r, k, s16)
            })?;
        }
        let units = r.u32()? as usize;
        if !units.is_multiple_of(11) {
            bail!("{}", trf!("缩略图单元数 {units} 不是 11 的倍数", "Thumbnail unit count {units} is not a multiple of 11"));
        }
        g.thumbnails = list(r, units / 11, |r| {
            let strings = [typed_str(r)?, typed_str(r)?, typed_str(r)?, typed_str(r)?, typed_str(r)?, typed_str(r)?, typed_str(r)?, typed_str(r)?];
            Ok(Thumbnail { strings, ints: [typed_int(r)?, typed_int(r)?, typed_int(r)?] })
        })?;
        let n = r.count_u32(6)?;
        g.scene_names = list(r, n, typed_str)?;
        g.regist_cg = self.regist_cg(r)?;
        g.regist_scene = self.regist_scene(r)?;
        Ok(g)
    }

    /// v02～v05.1 的 `_voice` / `_multi` / `_sound` 三张表；旧版前面有 XOR 密钥。
    fn old_sound_tables(&self, r: &mut Reader<'_>, g: &mut GameSystem) -> Result<()> {
        let key = if self.v.legacy() {
            g.xor_key = r.u8()?;
            Some(g.xor_key)
        } else {
            None
        };
        let n = usize::from(r.u8()?);
        g.voices = list(r, n, |r| {
            let flag = Some(r.u8()?);
            Ok(SoundSet { flag, name: self.str(r, key)?, primary: self.str_list8(r, key)?, secondary: self.str_list8(r, None)? })
        })?;
        let n = usize::from(r.u8()?);
        g.byte_groups = list(r, n, |r| {
            let name = self.str(r, key)?;
            let k = usize::from(r.u8()?);
            Ok(ByteGroup { name, values: r.take(k)?.to_vec() })
        })?;
        let n = usize::from(r.u8()?);
        g.sound_groups =
            list(r, n, |r| Ok(SoundSet { flag: None, name: self.str(r, key)?, primary: self.str_list8(r, key)?, secondary: self.str_list8(r, None)? }))?;
        Ok(())
    }

    fn key(&self, r: &mut Reader<'_>) -> Result<Vec<u8>> {
        let n = r.u32()? as usize;
        let raw = r.take(n).context(tr!("LINK 密钥长度超出文件", "LINK key length exceeds the file"))?;
        Ok(if self.skip_key { Vec::new() } else { raw.to_vec() })
    }

    fn strings_places(&self, r: &mut Reader<'_>, g: &mut GameSystem) -> Result<()> {
        let n = r.count_u32(2)?;
        g.strings = list(r, n, s16)?;
        let n = r.count_u32(6)?;
        g.places = list(r, n, |r| Ok(Place { name: s16(r)?, value: r.u32()? }))?;
        Ok(())
    }

    /// `_regist_cg`：单元数后接若干组 (名字, 项数, 项数 × (名字, 坐标, 值))，每组占 2 + 3n 个单元。
    fn regist_cg(&self, r: &mut Reader<'_>) -> Result<Vec<CgGroup>> {
        let units = r.u32()? as u64;
        let mut used = 0u64;
        let mut out = Vec::new();
        while used < units {
            let name = typed_str(r)?;
            let n = typed_int(r)? as usize;
            used += 2 + 3 * n as u64;
            if used > units {
                bail!("{}", trf!("CG 登记表超出了它声明的单元数 {units}", "CG registry exceeds its declared unit count {units}"));
            }
            let items = list(r, n, |r| {
                let name = typed_str(r)?;
                typed(r, 2)?;
                Ok(CgItem { name, x: r.u32()?, y: r.u32()?, value: typed_int(r)? })
            })?;
            out.push(CgGroup { name, items });
        }
        Ok(out)
    }

    fn regist_scene(&self, r: &mut Reader<'_>) -> Result<Vec<SceneGroup>> {
        let units = r.u32()? as u64;
        let mut used = 0u64;
        let mut out = Vec::new();
        while used < units {
            let name = typed_str(r)?;
            let n = typed_int(r)? as usize;
            used += 2;
            let items = list(r, n, |r| {
                if self.at_least(58) {
                    let name = typed_str(r)?;
                    let k = typed_int(r)? as usize;
                    used += 2 + k as u64;
                    Ok(SceneItem { name, scenes: list(r, k, typed_str)? })
                } else {
                    used += 2;
                    let scene = typed_str(r)?;
                    Ok(SceneItem { name: typed_str(r)?, scenes: vec![scene] })
                }
            })?;
            if used > units {
                bail!("{}", trf!("场景登记表超出了它声明的单元数 {units}", "Scene registry exceeds its declared unit count {units}"));
            }
            out.push(SceneGroup { name, items });
        }
        Ok(out)
    }

    fn write_system(&self, w: &mut Writer, g: &GameSystem) -> Result<()> {
        let v = self.v.0;
        if v != 20 {
            w.u16(g.version_marker);
        }
        w.u32(g.width);
        w.u32(g.height);
        w.len_u8(g.startup.len(), tr!("启动配置字节数", "startup config byte count"))?;
        w.bytes(&g.startup);
        self.put_title_str(w, &g.title)?;
        self.put_title_str(w, &g.append_title)?;
        self.put_title_str(w, &g.brand)?;
        if v == 20 {
            self.put_title_str(w, &g.copyright)?;
        }
        w.u8(g.name_mode);
        self.put_title_str(w, &g.given_name)?;
        self.put_title_str(w, &g.family_name)?;
        w.len_u8(g.install.len(), tr!("安装表项数", "install table entry count"))?;
        for i in &g.install {
            self.put_str(w, &i.file, None)?;
            self.put_str(w, &i.media, None)?;
        }
        let slot_count = match v {
            20 => 0,
            ..=51 => 3,
            _ => 4,
        };
        if g.slots.len() != slot_count {
            bail!(
                "{}",
                tr!(
                    format!("本版本 slots 必须正好 {slot_count} 个，现在是 {} 个", g.slots.len()),
                    format!("This version requires exactly {slot_count} {}, got {}", vnab_core::log::noun(slot_count, "slots"), g.slots.len())
                )
            );
        }
        g.slots.iter().for_each(|&s| w.u32(s));
        if v <= 51 {
            self.write_old_sound_tables(w, g)?;
            w.len_u32(g.key.len(), tr!("密钥长度", "key length"))?;
            w.bytes(&g.key);
            if v == 51 {
                self.write_strings_places(w, g)?;
            }
            return Ok(());
        }
        if self.at_least(55) {
            w.u8(g.name_selection);
        }
        let have = [&g.setting1, &g.setting2, &g.setting3].map(Option::is_some);
        if g.settings_present != Some(have) {
            let flags = |b: [bool; 3]| format!("[{}, {}, {}]", b[0], b[1], b[2]);
            let declared = g.settings_present.map_or_else(|| tr!("未提供", "none").to_owned(), flags);
            let actual = flags(have);
            bail!(
                "{}",
                trf!("settings_present 为 {declared}，与 setting1～3 实际状态 {actual} 不一致", "settings_present is {declared}, but setting1–3 are {actual}")
            );
        }
        for tag in [&g.setting1, &g.setting2, &g.setting3] {
            match tag {
                Some(tag) => {
                    w.u8(1);
                    write_setting_tag(w, tag)?;
                }
                None => w.u8(0),
            }
        }
        if self.at_least(53) {
            w.len_u32(g.triples.len(), tr!("三元组数", "triple count"))?;
            g.triples.iter().flatten().for_each(|&v| w.u32(v));
        }
        w.len_u32(g.key.len(), tr!("密钥长度", "key length"))?;
        w.bytes(&g.key);
        w.len_u8(g.demos.len(), tr!("演示数", "demo count"))?;
        for d in &g.demos {
            put_s16(w, &d.name)?;
            write_demo(w, &d.commands).with_context(|| trf!("演示“{}”", "demo \"{}\"", d.name))?;
        }
        self.write_strings_places(w, g)?;
        if !self.at_least(53) {
            return Ok(());
        }
        if self.at_least(54) {
            put_s16(w, &g.nested_name)?;
            w.len_u32(g.nested.len(), tr!("嵌套列表数", "nested list count"))?;
            for inner in &g.nested {
                w.len_u32(inner.len(), tr!("嵌套列表长度", "nested list length"))?;
                inner.iter().try_for_each(|s| put_s16(w, s))?;
            }
        }
        w.len_u32(g.thumbnails.len() * 11, tr!("缩略图单元数", "thumbnail unit count"))?;
        for t in &g.thumbnails {
            t.strings.iter().try_for_each(|s| put_typed_str(w, s))?;
            t.ints.iter().for_each(|&i| put_typed_int(w, i));
        }
        w.len_u32(g.scene_names.len(), tr!("场景名数", "scene name count"))?;
        g.scene_names.iter().try_for_each(|s| put_typed_str(w, s))?;
        let units: usize = g.regist_cg.iter().map(|g| 2 + 3 * g.items.len()).sum();
        w.len_u32(units, tr!("CG 登记单元数", "CG registry unit count"))?;
        for group in &g.regist_cg {
            put_typed_str(w, &group.name)?;
            put_typed_int(w, group.items.len() as u32);
            for i in &group.items {
                put_typed_str(w, &i.name)?;
                w.u32(2);
                w.u32(i.x);
                w.u32(i.y);
                put_typed_int(w, i.value);
            }
        }
        let new = self.at_least(58);
        let units: usize = g.regist_scene.iter().map(|g| 2 + g.items.iter().map(|i| if new { 2 + i.scenes.len() } else { 2 }).sum::<usize>()).sum();
        w.len_u32(units, tr!("场景登记单元数", "scene registry unit count"))?;
        for group in &g.regist_scene {
            put_typed_str(w, &group.name)?;
            put_typed_int(w, group.items.len() as u32);
            for i in &group.items {
                if new {
                    put_typed_str(w, &i.name)?;
                    put_typed_int(w, i.scenes.len() as u32);
                    i.scenes.iter().try_for_each(|s| put_typed_str(w, s))?;
                } else {
                    let [scene] = &i.scenes[..] else {
                        bail!(
                            "{}",
                            trf!("v05.8 之前的场景登记项“{}”必须正好 1 个场景", "Scene registry entry \"{}\" must have exactly 1 scene before v05.8", i.name)
                        )
                    };
                    put_typed_str(w, scene)?;
                    put_typed_str(w, &i.name)?;
                }
            }
        }
        Ok(())
    }

    fn write_old_sound_tables(&self, w: &mut Writer, g: &GameSystem) -> Result<()> {
        let key = self.v.legacy().then_some(g.xor_key);
        if let Some(k) = key {
            w.u8(k);
        }
        w.len_u8(g.voices.len(), tr!("语音组数", "voice group count"))?;
        for s in &g.voices {
            w.u8(s.flag.with_context(|| trf!("语音组“{}”缺少 flag", "voice group \"{}\" has no flag", s.name))?);
            self.put_str(w, &s.name, key)?;
            self.put_str_list8(w, &s.primary, key)?;
            self.put_str_list8(w, &s.secondary, None)?;
        }
        w.len_u8(g.byte_groups.len(), tr!("字节组数", "byte group count"))?;
        for b in &g.byte_groups {
            self.put_str(w, &b.name, key)?;
            w.len_u8(b.values.len(), tr!("字节组长度", "byte group length"))?;
            w.bytes(&b.values);
        }
        w.len_u8(g.sound_groups.len(), tr!("音效组数", "sound group count"))?;
        for s in &g.sound_groups {
            if s.flag.is_some() {
                bail!("{}", trf!("音效组“{}”不能有 flag", "sound group \"{}\" cannot have a flag", s.name));
            }
            self.put_str(w, &s.name, key)?;
            self.put_str_list8(w, &s.primary, key)?;
            self.put_str_list8(w, &s.secondary, None)?;
        }
        Ok(())
    }

    fn write_strings_places(&self, w: &mut Writer, g: &GameSystem) -> Result<()> {
        w.len_u32(g.strings.len(), tr!("字符串表长度", "string table length"))?;
        g.strings.iter().try_for_each(|s| put_s16(w, s))?;
        w.len_u32(g.places.len(), tr!("地点表长度", "place table length"))?;
        for p in &g.places {
            put_s16(w, &p.name)?;
            w.u32(p.value);
        }
        Ok(())
    }

    // ------------------------------------------------------------ Pattern

    fn pattern(&mut self, r: &mut Reader<'_>) -> Result<Pattern> {
        let v = self.v.0;
        let mut p = Pattern::default();
        let key = if self.v.legacy() {
            p.xor_key = r.u8()?;
            Some(p.xor_key)
        } else {
            None
        };
        let n = r.count_u32(1)?;
        p.items = list(r, n, |r| {
            let name = self.str(r, key)?;
            let mut item = PatternItem { name, ..Default::default() };
            match v {
                20 | 30 => {}
                ..=56 => {
                    let k = usize::from(r.u8()?);
                    if k > 0 {
                        item.files = Some(list(r, k, |r| self.str(r, key))?);
                    }
                }
                _ => match r.u8()? {
                    0 => {}
                    1 => {
                        let k = r.count_u32(2)?;
                        item.files = Some(list(r, k, s16)?);
                    }
                    2 => item.position = Some(PositionRef { name: s16(r)?, x: r.u32()?, y: r.u32()? }),
                    3 => item.convert = Some(ConvertRef { name: s16(r)?, flags: r.u32()? }),
                    k => bail!("{}", trf!("Pattern 项“{}”的类型 {k} 未知", "Pattern item \"{}\" has unknown type {k}", item.name)),
                },
            }
            Ok(item)
        })?;
        let n = r.count_u32(1)?;
        p.layer_sets = list(r, n, |r| {
            let k = usize::from(r.u8()?);
            u32s(r, k)
        })?;
        let group = |r: &mut Reader<'_>| -> Result<Vec<NamedGroup>> {
            let n = r.count_u32(3)?;
            list(r, n, |r| {
                let name = self.str(r, key)?;
                let k = if v >= 56 { usize::from(r.u16()?) } else { usize::from(r.u8()?) };
                Ok(NamedGroup { name, items: u32s(r, k)? })
            })
        };
        p.groups = group(r)?;
        p.groups2 = group(r)?;
        Ok(p)
    }

    fn write_pattern(&self, w: &mut Writer, p: &Pattern) -> Result<()> {
        let v = self.v.0;
        let key = self.v.legacy().then_some(p.xor_key);
        if let Some(k) = key {
            w.u8(k);
        }
        w.len_u32(p.items.len(), tr!("Pattern 项数", "Pattern item count"))?;
        for (i, item) in p.items.iter().enumerate() {
            self.put_str(w, &item.name, key)?;
            let extra = item.position.is_some() as u8 + item.convert.is_some() as u8 + item.files.is_some() as u8;
            if extra > 1 {
                bail!(
                    "{}",
                    trf!(
                        "Pattern 第 {i} 项“{}”同时写了 files / position / convert 中的多个",
                        "Pattern item {i} \"{}\" sets more than one of files / position / convert",
                        item.name
                    )
                );
            }
            match v {
                20 | 30 => {
                    if extra != 0 {
                        bail!("{}", trf!("v02/v03 的 Pattern 项“{}”只能有名字", "Pattern item \"{}\" can only have a name in v02/v03", item.name));
                    }
                }
                ..=56 => {
                    if item.position.is_some() || item.convert.is_some() {
                        bail!(
                            "{}",
                            trf!(
                                "v05.7 之前的 Pattern 项“{}”不支持 position / convert",
                                "Pattern item \"{}\" cannot use position / convert before v05.7",
                                item.name
                            )
                        );
                    }
                    let files = item.files.as_deref().unwrap_or_default();
                    self.put_str_list8(w, files, key)?;
                }
                _ => {
                    if let Some(files) = &item.files {
                        w.u8(1);
                        w.len_u32(files.len(), tr!("文件名数", "file name count"))?;
                        files.iter().try_for_each(|s| put_s16(w, s))?;
                    } else if let Some(p) = &item.position {
                        w.u8(2);
                        put_s16(w, &p.name)?;
                        w.u32(p.x);
                        w.u32(p.y);
                    } else if let Some(c) = &item.convert {
                        w.u8(3);
                        put_s16(w, &c.name)?;
                        w.u32(c.flags);
                    } else {
                        w.u8(0);
                    }
                }
            }
        }
        w.len_u32(p.layer_sets.len(), tr!("图层资源组数", "layer resource set count"))?;
        for set in &p.layer_sets {
            w.len_u8(set.len(), tr!("图层资源组长度", "layer resource set length"))?;
            set.iter().for_each(|&x| w.u32(x));
        }
        for table in [&p.groups, &p.groups2] {
            w.len_u32(table.len(), tr!("分组数", "group count"))?;
            for g in table {
                self.put_str(w, &g.name, key)?;
                if v >= 56 {
                    w.len_u16(g.items.len(), tr!("分组长度", "group length"))?
                } else {
                    w.len_u8(g.items.len(), tr!("分组长度", "group length"))?
                }
                g.items.iter().for_each(|&x| w.u32(x));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ SceneLabel

    fn labels(&mut self, r: &mut Reader<'_>, xor: u8) -> Result<Vec<SceneLabel>> {
        let key = self.v.legacy().then_some(xor);
        let n = r.count_u32(10)?;
        list(r, n, |r| Ok(SceneLabel { name: self.str(r, key)?, script: r.u32()?, entry: r.u32()? }))
    }

    fn write_labels(&self, w: &mut Writer, labels: &[SceneLabel], xor: u8) -> Result<()> {
        let key = self.v.legacy().then_some(xor);
        w.len_u32(labels.len(), tr!("SceneLabel 数", "SceneLabel count"))?;
        for l in labels {
            self.put_str(w, &l.name, key)?;
            w.u32(l.script);
            w.u32(l.entry);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- SettingTag

fn setting_tag(r: &mut Reader<'_>, depth: usize) -> Result<SettingTag> {
    if depth > 64 {
        bail!("{}", trf!("设置树嵌套超过 64 层", "Settings tree is nested deeper than 64 levels"));
    }
    let name = s16(r)?;
    let n = r.count_u32(4)?;
    let pairs = list(r, n, |r| Ok([s16(r)?, s16(r)?]))?;
    let n = r.count_u32(6)?;
    let children = list(r, n, |r| setting_tag(r, depth + 1))?;
    Ok(SettingTag { name, pairs, children })
}

fn write_setting_tag(w: &mut Writer, tag: &SettingTag) -> Result<()> {
    put_s16(w, &tag.name)?;
    w.len_u32(tag.pairs.len(), tr!("设置键值对数", "settings key-value pair count"))?;
    for [k, v] in &tag.pairs {
        put_s16(w, k)?;
        put_s16(w, v)?;
    }
    w.len_u32(tag.children.len(), tr!("设置子节点数", "settings child node count"))?;
    tag.children.iter().try_for_each(|c| write_setting_tag(w, c))
}

// ---------------------------------------------------------------- Demo

fn demo(r: &mut Reader<'_>) -> Result<Vec<DemoCommand>> {
    let at = r.pos();
    if r.take(DEMO_MAGIC.len())? != DEMO_MAGIC {
        bail!("{}", trf!("0x{at:X} 处缺少 [Demo3.0] 标记", "Missing [Demo3.0] marker at 0x{at:X}"));
    }
    let n = usize::from(r.u16()?);
    list(r, n, |r| {
        let kind = r.u8()?;
        let at = r.pos();
        let len = r.u8()?;
        if len < 2 {
            bail!("{}", trf!("0x{at:X} 处的演示命令长度 {len} 小于 2", "Demo command length {len} at 0x{at:X} is less than 2"));
        }
        let payload = r.take(usize::from(len) - 2)?;
        // 已知的命令要解得出、编得回；不认识的命令（长度写在前面）原样保留。
        if kind > 9 {
            return Ok(DemoCommand::Raw { kind, hex: crate::io::hex(payload) });
        }
        parse_demo(kind, payload).filter(|c| demo_payload(c).ok().as_deref() == Some(payload)).with_context(|| {
            trf!("0x{at:X} 处的演示命令 {kind} 参数不对：{}", "demo command {kind} at 0x{at:X} has bad arguments: {}", crate::io::hex(payload))
        })
    })
}

fn parse_demo(kind: u8, payload: &[u8]) -> Option<DemoCommand> {
    let mut r = Reader::new(payload);
    let text = |r: &mut Reader<'_>| -> Option<String> {
        let n = usize::from(r.u8().ok()?);
        utf16(r.take(n).ok()?).ok()
    };
    let c = match kind {
        0 => DemoCommand::End,
        1 => DemoCommand::Next,
        2 => DemoCommand::Wait { mode: r.u8().ok()?, ticks: r.i32().ok()? },
        3 => DemoCommand::Sound { mode: r.u8().ok()?, arg: r.u8().ok()?, name: text(&mut r)? },
        4 => DemoCommand::Load { slot: r.u8().ok()?, name: text(&mut r)? },
        5 => DemoCommand::Transit { effect: text(&mut r)?, step: r.i32().ok()?, mask: text(&mut r)? },
        6 => DemoCommand::Disp { slot: r.u8().ok()?, visible: r.u8().ok()? },
        7 => DemoCommand::Update,
        8 => DemoCommand::Move { slot: r.u8().ok()?, duration: r.i32().ok()?, from: [r.i32().ok()?, r.i32().ok()?], to: [r.i32().ok()?, r.i32().ok()?] },
        9 => DemoCommand::Pos { slot: r.u8().ok()?, at: [r.i32().ok()?, r.i32().ok()?] },
        _ => return None,
    };
    r.is_end().then_some(c)
}

fn demo_kind(c: &DemoCommand) -> u8 {
    match c {
        DemoCommand::End => 0,
        DemoCommand::Next => 1,
        DemoCommand::Wait { .. } => 2,
        DemoCommand::Sound { .. } => 3,
        DemoCommand::Load { .. } => 4,
        DemoCommand::Transit { .. } => 5,
        DemoCommand::Disp { .. } => 6,
        DemoCommand::Update => 7,
        DemoCommand::Move { .. } => 8,
        DemoCommand::Pos { .. } => 9,
        DemoCommand::Raw { kind, .. } => *kind,
    }
}

fn demo_payload(c: &DemoCommand) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    let text = |w: &mut Writer, s: &str| -> Result<()> {
        let b = utf16_bytes(s);
        w.len_u8(b.len(), &trf!("演示文本“{s}”的字节数", "byte count of demo text \"{s}\""))?;
        w.bytes(&b);
        Ok(())
    };
    match c {
        DemoCommand::End | DemoCommand::Next | DemoCommand::Update => {}
        DemoCommand::Wait { mode, ticks } => {
            w.u8(*mode);
            w.i32(*ticks);
        }
        DemoCommand::Sound { mode, arg, name } => {
            w.u8(*mode);
            w.u8(*arg);
            text(&mut w, name)?;
        }
        DemoCommand::Load { slot, name } => {
            w.u8(*slot);
            text(&mut w, name)?;
        }
        DemoCommand::Transit { effect, step, mask } => {
            text(&mut w, effect)?;
            w.i32(*step);
            text(&mut w, mask)?;
        }
        DemoCommand::Disp { slot, visible } => {
            w.u8(*slot);
            w.u8(*visible);
        }
        DemoCommand::Move { slot, duration, from, to } => {
            w.u8(*slot);
            w.i32(*duration);
            [from[0], from[1], to[0], to[1]].iter().for_each(|&v| w.i32(v));
        }
        DemoCommand::Pos { slot, at } => {
            w.u8(*slot);
            w.i32(at[0]);
            w.i32(at[1]);
        }
        DemoCommand::Raw { hex, .. } => w.bytes(&crate::io::unhex(hex)?),
    }
    Ok(w.finish())
}

fn write_demo(w: &mut Writer, commands: &[DemoCommand]) -> Result<()> {
    w.bytes(DEMO_MAGIC);
    w.len_u16(commands.len(), tr!("演示命令数", "demo command count"))?;
    for c in commands {
        let payload = demo_payload(c)?;
        w.u8(demo_kind(c));
        w.len_u8(payload.len() + 2, tr!("演示命令长度", "demo command length"))?;
        w.bytes(&payload);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 旧版：显示文字按 `text`，标识符按 `names`，各自往返。
    #[test]
    fn legacy_encodings() {
        let ctx = Ctx { v: Version(20), cp: LegacyCp { text: Codepage::Gbk, names: Codepage::Utf8 }, bad: Default::default(), skip_key: false };
        let mut w = Writer::new();
        ctx.put_title_str(&mut w, "汉化标题").unwrap();
        ctx.put_str(&mut w, "立绘_甲", Some(0x5A)).unwrap();
        let bytes = w.finish();
        let gbk = text::encode("汉化标题", Codepage::Gbk).unwrap();
        assert_eq!(&bytes[1..1 + gbk.len()], &gbk[..]);
        let mut r = Reader::new(&bytes);
        assert_eq!(ctx.title_str(&mut r).unwrap(), "汉化标题");
        assert_eq!(ctx.str(&mut r, Some(0x5A)).unwrap(), "立绘_甲");
        assert!(r.is_end());
        // 解不出的字节数得出来。
        let mut r = Reader::new(&bytes);
        let wrong = Ctx { v: Version(20), cp: LegacyCp { text: Codepage::Utf8, names: Codepage::Utf8 }, bad: Default::default(), skip_key: false };
        wrong.title_str(&mut r).unwrap();
        assert!(wrong.bad.get() > 0 && ctx.bad.get() == 0);
        // 默认（只给一个编码）时标识符仍是 cp932。
        let cp: LegacyCp = Codepage::Gbk.into();
        assert_eq!(cp.names, Codepage::Cp932);
    }

    /// 已知的演示命令参数不对报错；不认识的命令原样保留、写得回去。
    #[test]
    fn demo_commands() {
        let file = |kind: u8, payload: &[u8]| {
            let mut b = DEMO_MAGIC.to_vec();
            b.extend(1u16.to_le_bytes());
            b.extend([kind, payload.len() as u8 + 2]);
            b.extend(payload);
            b
        };
        let read = |b: &[u8]| demo(&mut Reader::new(b));
        assert!(read(&file(2, &[1, 2, 0, 0, 0])).is_ok());
        assert!(read(&file(2, &[1, 2, 0])).is_err());
        assert!(read(&file(1, &[9])).is_err());
        let b = file(77, &[9, 8]);
        let c = read(&b).unwrap();
        assert!(matches!(c[0], DemoCommand::Raw { kind: 77, .. }));
        let mut w = Writer::new();
        write_demo(&mut w, &c).unwrap();
        assert_eq!(w.finish(), b);
    }

    /// 只有 v05 的文件头带 `.N`；v02 后面的 `.` 是画面宽度的字节。
    #[test]
    fn header_forms() {
        let head = |b: &[u8]| {
            let mut r = Reader::new(b);
            (read_header(&mut r).unwrap(), r.pos())
        };
        assert_eq!(head(b"[SCR-PARAMS]v05.8\x01\0").0, "[SCR-PARAMS]v05.8");
        assert_eq!(head(b"[SCR-PARAMS]v05\x01\0").0, "[SCR-PARAMS]v05");
        assert_eq!(head(b"[SCR-PARAMS]v02.1\0\0"), ("[SCR-PARAMS]v02".to_owned(), 15));
        assert!(Version::from_header("[SCR-PARAMS]v05.9").is_err());
    }
}
