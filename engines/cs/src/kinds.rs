//! 文件种类的识别与分派：命令行（`scr` / `data` / `msg`）和资源浏览器都从这里把资源转成可编辑文本、再转回去。
//!
//! 识别看内容签名；CSV 没有签名，引擎把它当文本读，按扩展名；SET、cglist.dat 没有签名，看游戏脚本里写的表格位置
//!（[`crate::tables::Detector`]）。

use anyhow::{Context, Result, bail, ensure};

use crate::picture::{Step, Timeline};
use crate::text::Codepage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int,
    Hg,
    Png,
    Ogg,
    /// RIFF WAVE（声音）。
    Wav,
    Mpeg,
    Cst,
    Cstl,
    Lv,
    Lpb,
    Tag,
    Psz,
    Kcs,
    Anm,
    Fes,
    Qdb,
    Set,
    CgList,
    Kx2,
    Csv,
    Save,
    Other,
}

/// 按内容签名（CSV 按扩展名）；没有签名的 SET、CG 鉴赏表要用 [`crate::tables::Detector::kind`]。
pub fn detect(name: &str, b: &[u8]) -> Kind {
    if crate::int::is_int(b) {
        Kind::Int
    } else if crate::hg::is_hg(b) {
        Kind::Hg
    } else if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        Kind::Png
    } else if b.starts_with(b"OggS") && vnab_core::media::is_ogg_video(b) {
        Kind::Mpeg
    } else if b.starts_with(b"OggS") {
        Kind::Ogg
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") {
        Kind::Wav
    } else if b.starts_with(&[0, 0, 1, 0xBA]) {
        Kind::Mpeg
    } else if crate::cst::is_cst(b) {
        Kind::Cst
    } else if b.starts_with(b"CSTL") {
        Kind::Cstl
    } else if b.starts_with(b"LPD\0") {
        Kind::Lpb
    } else if b.starts_with(b"PSZ\0") {
        Kind::Psz
    } else if crate::kcs::is_kcs(b) {
        Kind::Kcs
    } else if crate::anm::is_anm(b) {
        Kind::Anm
    } else if crate::fes::is_fes(b) {
        Kind::Fes
    } else if crate::qdb::is_qdb(b) {
        Kind::Qdb
    } else if crate::kx2::is_kx2(b) {
        Kind::Kx2
    } else if crate::save::is_save(b) {
        Kind::Save
    } else if crate::game::ext_of(name) == "lv" {
        Kind::Lv
    } else if crate::game::ext_of(name) == "tag" {
        Kind::Tag
    } else if crate::game::ext_of(name) == "csv" {
        Kind::Csv
    } else {
        Kind::Other
    }
}

/// 可编辑文本的扩展名（加在原文件名后面）。
pub fn text_ext(kind: Kind) -> &'static str {
    match kind {
        Kind::Set | Kind::CgList | Kind::Kx2 | Kind::Save | Kind::Cstl => "toml",
        // QDB 是制表符分隔的表格文本。
        _ => "txt",
    }
}

/// 可编辑文本归哪一类（工作目录的 `<类>\txt`、`<类>\wk`，与 `scr` / `data` / `save export` 一致）。
pub fn text_dir(kind: Kind) -> vnab_core::workplace::Text {
    use vnab_core::workplace::Text;
    match kind {
        Kind::Qdb | Kind::Set | Kind::CgList | Kind::Kx2 | Kind::Csv => Text::Data,
        Kind::Save => Text::Save,
        _ => Text::Scr,
    }
}

/// 格式名（预览信息行的第一项）：文件头写的签名 + 是什么。
pub fn describe(kind: Kind, b: &[u8]) -> &'static str {
    match kind {
        Kind::Cst => tr!("CatScene 剧本（CST）", "CatScene scene (CST)"),
        Kind::Cstl => tr!("CatScene 多语言台词（CSTL）", "CatScene multilingual dialogue (CSTL)"),
        Kind::Lv => tr!("语音口型曲线（LV）", "Voice lip-sync curve (LV)"),
        Kind::Lpb => tr!("口型数据（LPB / LPD）", "Lip data (LPB / LPD)"),
        Kind::Tag => tr!("语音标签（TAG）", "Voice markers (TAG)"),
        Kind::Psz => tr!("PSZ 压缩的 PSB 模型", "PSZ-compressed PSB model"),
        Kind::Kcs if b.get(4..8) == Some(&2u32.to_le_bytes()) => tr!("KCS 字节码第 2 版", "KCS bytecode version 2"),
        Kind::Kcs => tr!("KCS 字节码", "KCS bytecode"),
        Kind::Anm => tr!("ANM 帧动画脚本", "ANM frame animation script"),
        Kind::Fes => tr!("FES 画面脚本", "FES screen script"),
        Kind::Qdb => tr!("KCDB 定宽表（QDB）", "KCDB fixed-width table (QDB)"),
        Kind::Set => tr!("SET 节点树", "SET node tree"),
        Kind::CgList => tr!("CG 鉴赏表（cglist）", "CG gallery table (cglist)"),
        Kind::Kx2 => tr!("KX2 三角形网格", "KX2 triangle mesh"),
        Kind::Csv => tr!("CSV 表格", "CSV table"),
        Kind::Save => tr!("CSS 容器（存档）", "CSS container (save)"),
        _ => "",
    }
}

/// 压缩（预览信息行的“压缩”一项）：CST、FES 头里的压缩长度不是 0 时正文是 zlib；KCS（0x34 起）、KCDB（0x0C 起）、
/// CSS（0x10 起）总是 zlib；别的不压缩。
pub fn compression(kind: Kind, b: &[u8]) -> &'static str {
    let packed_at = |at: usize| b.get(at..at + 4).is_some_and(|x| x != [0; 4]);
    match kind {
        Kind::Cst if packed_at(8) => "zlib",
        Kind::Fes if packed_at(4) => "zlib",
        Kind::Kcs | Kind::Qdb | Kind::Save => "zlib",
        Kind::Psz => "zlib（PSZ）",
        _ => "",
    }
}

/// 转成可编辑文本（`name` 写进文件头注释），字符串按 cp932 读；不是能转的种类返回 None。
pub fn to_text(kind: Kind, name: &str, b: &[u8]) -> Result<Option<String>> {
    Ok(to_text_with(kind, name, b, crate::text::Read::Given(Codepage::Cp932), &crate::vpath::Table::default())?.map(|(t, _)| t))
}

/// 识别 KCS 脚本使用的宿主函数表（按虚拟路径 `类别:…` 或封包名在 `startup.xml` 中的类别）。
pub fn kcs_table(name: &str, vp: &crate::vpath::Table) -> Option<crate::kcs::natives::Table> {
    let cat = match name.split_once(':') {
        Some((c, _)) if c.len() > 1 && !c.contains(['\\', '/']) => Some(c.to_owned()),
        _ => name.split(['\\', '/']).rev().find(|s| s.to_ascii_lowercase().ends_with(".int")).and_then(|i| vp.category_of(i)).map(|c| c.name.clone()),
    };
    cat.and_then(|c| crate::kcs::natives::Table::for_category(&c))
}

/// 转成可编辑文本，字符串按 `read` 读（`auto` 时只解析一次二进制，在原始字节切片上探测编码，见 [`crate::text::Read::resolve`]）。
/// 返回文本和用的编码；编码写进文本里（`.encoding`、`.kcs … encoding=`、`.fes encoding=`、`.csv encoding=`、TOML 的 `encoding`），
/// 回编照它。解不出的字节写成转义（无损），用 [`crate::text::undecodable_export`] 看有没有。
/// `name` 是虚拟路径（`kcs:main.kcs`）或 `封包/成员`；`vp` 是这个游戏的 startup.xml，不在游戏里就传空表。
pub fn to_text_with(kind: Kind, name: &str, b: &[u8], read: crate::text::Read, vp: &crate::vpath::Table) -> Result<Option<(String, Codepage)>> {
    if !has_text(kind) {
        return Ok(None);
    }
    let default_cp = || match read {
        crate::text::Read::Given(cp) => cp,
        crate::text::Read::Auto(_) => crate::text::ENGINE,
    };
    let out = match kind {
        Kind::Cst => {
            let s = crate::cst::Scene::parse_read(b, read)?;
            (s.disasm_named(name), s.codepage)
        }
        Kind::Cstl => (crate::cstl::Cstl::parse(b)?.to_toml()?, Codepage::Utf8),
        // native 用哪张宿主函数表按脚本所在的类别认：虚拟路径 `类别:…`，或路径里的封包（按 startup.xml 换成类别名）。
        Kind::Kcs => {
            let table = kcs_table(name, vp);
            let s = crate::kcs::Script::parse(b)?;
            let samples: Vec<&[u8]> = s.strings.iter().map(|x| x.bytes.as_slice()).collect();
            let cp = read.script(&samples)?;
            (s.disasm_full(cp, name, table)?, cp)
        }
        Kind::Anm => (crate::anm::Anm::parse(b)?.disasm_named(name), default_cp()),
        Kind::Fes => {
            let f = crate::fes::Fes::parse_read(b, read)?;
            (f.disasm(name)?, f.codepage)
        }
        Kind::Qdb => {
            let q = crate::qdb::Qdb::parse(b)?;
            let cp = read.resolve(&q.raw_strings())?;
            (q.to_text(cp), cp)
        }
        Kind::Set => {
            let s = crate::set::Set::parse(b)?;
            let cp = read.resolve(&s.raw_strings())?;
            (s.to_toml(name, cp), cp)
        }
        Kind::CgList => {
            let c = crate::cglist::CgList::parse(b)?;
            let samples: Vec<&[u8]> = c.groups.iter().flat_map(|g| std::iter::once(g.name.as_slice()).chain(g.variants.iter().map(Vec::as_slice))).collect();
            let cp = read.resolve(&samples)?;
            (c.to_toml(name, cp), cp)
        }
        Kind::Kx2 => (crate::kx2::Kx2::parse(b)?.to_toml(name), default_cp()),
        Kind::Csv => {
            let cp = read.resolve(&[b])?;
            (crate::csv::to_text(b, cp)?, cp)
        }
        Kind::Save => {
            let s = crate::save::Save::parse(b)?;
            let cp = default_cp();
            (s.to_toml(name, cp, &vp.flags, &crate::save::Shapes::default())?, cp)
        }
        _ => bail!(tr!("这种文件没有可编辑的文本形式", "This kind of file has no editable text form")),
    };
    Ok(Some(out))
}

/// 有字符串、能转成可编辑文本的种类。
pub fn has_text(kind: Kind) -> bool {
    matches!(kind, Kind::Cst | Kind::Cstl | Kind::Kcs | Kind::Anm | Kind::Fes | Kind::Qdb | Kind::Set | Kind::CgList | Kind::Kx2 | Kind::Csv | Kind::Save)
}

/// 可编辑文本转回原格式（`orig` 是原文件，用来保留文本里没有的部分），按文本里写的编码。
pub fn from_text(kind: Kind, orig: &[u8], text: &str) -> Result<Vec<u8>> {
    from_text_with(kind, orig, text, None)
}

/// 可编辑文本转回原格式；`write` 指定写回编码（None = 按文本里写的编码）。换编码时先把转义里能解成字符的换回字符，
/// 再按新编码写；有字写不进去会报出是哪个字。
pub fn from_text_with(kind: Kind, orig: &[u8], text: &str, write: Option<Codepage>) -> Result<Vec<u8>> {
    let retargeted;
    let text = match write.filter(|_| has_strings(kind)) {
        Some(w) => {
            let from = declared(kind, text)?;
            retargeted = set_declared(kind, &crate::text::recode(text, from, w)?, w)?;
            retargeted.as_str()
        }
        None => text,
    };
    match kind {
        Kind::Cst => crate::cst::Scene::asm(orig, text),
        Kind::Cstl => crate::cstl::Cstl::from_toml(orig, text),
        Kind::Kcs => crate::kcs::Script::asm(orig, text),
        Kind::Anm => crate::anm::Anm::asm(text),
        Kind::Fes => crate::fes::Fes::asm(orig, text),
        Kind::Qdb => crate::qdb::Qdb::from_text(orig, text)?.build(),
        Kind::Set => crate::set::Set::from_toml(text)?.build(),
        Kind::CgList => crate::cglist::CgList::from_toml(text)?.build(),
        Kind::Kx2 => crate::kx2::Kx2::from_toml(text)?.build(),
        Kind::Csv => crate::csv::from_text(text),
        Kind::Save => crate::save::Save::from_toml(orig, text)?.build(),
        _ => bail!(tr!("这种文件没有可编辑的文本形式", "This kind of file has no editable text form")),
    }
}

/// 带字符串、编码写进文本里的种类。
pub fn has_strings(kind: Kind) -> bool {
    matches!(kind, Kind::Cst | Kind::Kcs | Kind::Fes | Kind::Qdb | Kind::Set | Kind::CgList | Kind::Csv | Kind::Save)
}

/// 一行里写编码的地方（去掉行首空白之后）；不是写编码的行返回 None。
fn encoding_field(kind: Kind, line: &str) -> Option<&str> {
    let t = line.trim_start();
    match kind {
        Kind::Cst | Kind::Qdb => t.strip_prefix(".encoding ").map(str::trim),
        Kind::Kcs | Kind::Fes | Kind::Csv => {
            let head = match kind {
                Kind::Kcs => ".kcs ",
                Kind::Fes => ".fes ",
                _ => ".csv ",
            };
            t.strip_prefix(head)?.split_whitespace().find_map(|kv| kv.strip_prefix("encoding="))
        }
        Kind::Set | Kind::CgList | Kind::Save => {
            let v = t.strip_prefix("encoding")?.trim_start().strip_prefix('=')?;
            Some(v.split('#').next().unwrap_or(v).trim().trim_matches('"'))
        }
        _ => None,
    }
}

/// 文本里写的编码；没写、写错名字都报错。
pub fn declared(kind: Kind, text: &str) -> Result<Codepage> {
    let name = text
        .lines()
        .find_map(|l| encoding_field(kind, l))
        .context(tr!("文本里没有写编码的那一行（重新导出）", "the text has no encoding line (export again)"))?;
    Codepage::parse(name)
}

/// 把文本里写的编码改成 `cp`；没有写编码的行就报错。
fn set_declared(kind: Kind, text: &str, cp: Codepage) -> Result<String> {
    let name = cp.name();
    let mut done = false;
    let mut out: Vec<String> = Vec::new();
    for l in text.lines() {
        match encoding_field(kind, l).filter(|_| !done) {
            None => out.push(l.to_owned()),
            Some(old) => {
                done = true;
                let t = l.trim_start();
                let lead = &l[..l.len() - t.len()];
                out.push(match kind {
                    Kind::Cst | Kind::Qdb => format!("{lead}.encoding {name}"),
                    Kind::Kcs | Kind::Fes | Kind::Csv => l.replacen(&format!("encoding={old}"), &format!("encoding={name}"), 1),
                    _ => format!("{lead}encoding = \"{name}\""),
                });
            }
        }
    }
    ensure!(done, "{}", tr!("文本里没有写编码的那一行（重新导出）", "the text has no encoding line (export again)"));
    let mut s = out.join("\n");
    if text.ends_with('\n') {
        s.push('\n');
    }
    Ok(s)
}

/// HG 的同名 .anm → 预览时间轴（帧 ID 换成帧下标）。只供浏览。ANM 里显示了不存在的帧时报错。
pub fn anm_timeline(anm: &[u8], frame_ids: &[u32]) -> Result<Option<Timeline>> {
    let t = crate::anm::Anm::parse(anm)?.timeline()?;
    anm_timeline_from(&t, frame_ids)
}

/// 由已展开的 `anm::Timeline` 构造预览时间轴，避免调用方重复解析 `.anm` 与展开时间轴。
pub fn anm_timeline_from(t: &crate::anm::Timeline, frame_ids: &[u32]) -> Result<Option<Timeline>> {
    if t.steps.is_empty() {
        return Ok(None);
    }
    let mut steps = Vec::with_capacity(t.steps.len());
    for s in &t.steps {
        let image = if s.visible {
            let i = frame_ids.iter().position(|&id| id == s.frame);
            let i = i.with_context(|| trf!("ANM 显示的帧 {} 在图里没有", "the ANM shows frame {}, which the image does not have", s.frame))?;
            i32::try_from(i)?
        } else {
            -1
        };
        steps.push(Step { image, ticks: s.ticks });
    }
    let n = t.steps.len();
    Ok(Some(Timeline { steps, loop_from: t.loop_to.unwrap_or(n) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_by_content() {
        assert_eq!(detect("x.bin", b"OggS\0\x02"), Kind::Ogg);
        assert_eq!(detect("x.bin", b"RIFF\x24\0\0\0WAVEfmt "), Kind::Wav);
        assert_eq!(detect("a.CSV", b"1,2"), Kind::Csv);
        // SET、CG 鉴赏表没有签名：不看扩展名、不看像不像（由脚本里写的位置定，见 tables）。
        assert_eq!(detect("CharList.set", b"\x68\x24\0\0"), Kind::Other);
        assert_eq!(detect("cglist.dat", &[0; 12]), Kind::Other);
        assert_eq!(detect("a.txt", b"hello"), Kind::Other);
        assert_eq!(text_ext(Kind::Set), "toml");
        assert_eq!(text_ext(Kind::Qdb), "txt");
        assert_eq!(text_dir(Kind::Cst), vnab_core::workplace::Text::Scr);
    }

    /// 换写回编码：文本里写编码的地方跟着改；没有那一行、编码名写错都报错，不当成 cp932。
    #[test]
    fn declared_encoding() {
        let csv = ".csv encoding=cp932 newline=lf\nあ\n";
        assert_eq!(declared(Kind::Csv, csv).unwrap(), Codepage::Cp932);
        assert_eq!(from_text_with(Kind::Csv, b"", csv, Some(Codepage::Gbk)).unwrap(), b"\xa4\xa2\n");
        assert_eq!(from_text_with(Kind::Csv, b"", csv, None).unwrap(), b"\x82\xa0\n");
        assert!(from_text_with(Kind::Csv, b"", "あ\n", Some(Codepage::Gbk)).is_err());
        assert!(declared(Kind::Csv, ".csv encoding=nope newline=lf\n").is_err());
        for (kind, line) in [
            (Kind::Cst, ".encoding cp932"),
            (Kind::Qdb, ".encoding cp932"),
            (Kind::Kcs, ".kcs version=0.0 encoding=cp932"),
            (Kind::Fes, ".fes encoding=cp932 newline=crlf"),
            (Kind::Set, "encoding = \"cp932\"  # x"),
            (Kind::CgList, "encoding = \"cp932\""),
            (Kind::Save, "encoding = \"cp932\""),
        ] {
            assert_eq!(declared(kind, &format!("; x\n{line}\n")).unwrap(), Codepage::Cp932, "{line}");
            assert_eq!(declared(kind, &set_declared(kind, line, Codepage::Big5).unwrap()).unwrap(), Codepage::Big5, "{line}");
            assert!(declared(kind, "x\n").is_err() && set_declared(kind, "x\n", Codepage::Gbk).is_err(), "{line}");
        }
    }

    /// 动画里显示了不存在的帧：报错，不当成不显示。
    #[test]
    fn missing_frames_are_errors() {
        use crate::anm::{Anm, Command, Param};
        let mut params = [Param::default(); 8];
        params[0].value = 5;
        params[1].value = 2;
        params[2].value = 2;
        let b = Anm { unknown_04: 0, unknown_0c: [0; 20], commands: vec![Command { op: 0, params }] }.build().unwrap();
        assert_eq!(anm_timeline(&b, &[4, 5]).unwrap().unwrap().steps, [Step { image: 1, ticks: 2 }]);
        assert!(anm_timeline(&b, &[4]).is_err());
    }
}
