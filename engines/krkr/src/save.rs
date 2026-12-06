//! 存档：KAG 的变量（`.ksd`、`.kdt`、`.blj` 等）。内容是一个 TJS 值：混淆或压缩的文本（见 [`crate::text`]），或者数据包
//! （见 [`crate::datapack`]）。可以单独是一个文件，也可以放在缩略图里：
//!
//! * BMP：接在图的后面（头里写的长度是图的）；
//! * PNG：`tjSs` 块（PackinOne）；
//! * JPEG：`FF EB` 段（PackinOne；一段 0x4000 字节，`FF` 写成 `FF 00`，段长按写出来的算）。
//!
//! PNG、JPEG 照 `PackinOne.dll` 的静态分析：找哪里 0x100132E0、PNG 0x100183B0 / 0x10017220、JPEG 0x10017410 / 0x1001C130。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vnab_core::workplace::{SAVE_OUT, Text};

use crate::datapack::is_datapack;
use crate::game::{Game, ext_of, file_name};
use crate::{images, text};

const PNG: &[u8] = b"\x89PNG\r\n\x1A\n";
const CHUNK: &[u8; 4] = b"tjSs";
/// JPEG 一段放多少（还没有换写 `FF`）。
const SEGMENT: usize = 0x4000;

/// 外面是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Plain,
    Bmp,
    Png,
    Jpeg,
}

/// 一个存档：外壳（图）和内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    pub shell: Shell,
    /// 内容前面、后面的字节（PNG 不含块的长度、类型、CRC，JPEG 不含段头）。
    head: Vec<u8>,
    tail: Vec<u8>,
    pub body: Vec<u8>,
}

/// 内容是不是存档（一个 TJS 值）。
pub(crate) fn is_body(b: &[u8]) -> bool {
    if is_datapack(b) || b.starts_with(&[0xFE, 0xFE]) {
        return true;
    }
    let decoded;
    let start: &[u8] = if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        // UTF-16LE 必须按完整的 2 字节码元读，防止非 ASCII 汉字低字节碰巧等于 `[`（0x5B）造成误判。
        let mut out = Vec::with_capacity(64);
        for &chunk in rest.as_chunks::<2>().0.iter().take(64) {
            let u = u16::from_le_bytes(chunk);
            if u < 0x80 {
                out.push(u as u8);
            } else {
                break;
            }
        }
        decoded = out;
        &decoded
    } else if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        rest.get(..rest.len().min(64)).unwrap_or(rest)
    } else {
        return false;
    };
    let start = start.trim_ascii_start();
    let start = start.strip_prefix(b"(const)").unwrap_or(start).trim_ascii_start();
    start.starts_with(b"%[") || start.starts_with(b"[")
}

/// PNG 的 `tjSs` 块：(块在哪, 内容)。
fn png_chunk(b: &[u8]) -> Option<(usize, &[u8])> {
    let mut at = PNG.len();
    loop {
        let n = u32::from_be_bytes(*b.get(at..)?.first_chunk()?) as usize;
        let data = b.get(at + 8..)?.get(..n)?;
        if b.get(at + 4..at + 8)? == CHUNK {
            return Some((at, data));
        }
        at += n.checked_add(12)?;
    }
}

/// JPEG 里连着的 `FF EB` 段：(从哪, 到哪)。
fn jpeg_segments(b: &[u8]) -> Option<(usize, usize)> {
    let mut at = 2;
    let mut found: Option<(usize, usize)> = None;
    loop {
        let &[mark, kind] = b.get(at..)?.first_chunk()?;
        if mark != 0xFF {
            return found;
        }
        let end = match kind {
            0xD9 => return found,
            // 只有标记、没有长度的。
            0x01 | 0xD0..=0xD8 => at + 2,
            0xFF => at + 1,
            _ => at + 2 + usize::from(u16::from_be_bytes(*b.get(at + 2..)?.first_chunk()?)).max(2),
        };
        match (kind, &mut found) {
            (0xEB, Some(f)) => f.1 = end,
            (0xEB, f) => *f = Some((at, end)),
            (_, Some(f)) => return Some(*f),
            _ => {}
        }
        at = end;
        if kind == 0xDA {
            // 压缩的图：到下一个真的标记。
            at += b.get(at..)?.windows(2).position(|w| w[0] == 0xFF && !matches!(w[1], 0 | 0xD0..=0xD7 | 0xFF))?;
        }
    }
}

fn unstuff(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut skip = false;
    for &c in b {
        if !(skip && c == 0) {
            out.push(c);
        }
        skip = c == 0xFF;
    }
    out
}

impl Save {
    /// 不是存档的给 None。
    pub fn parse(b: &[u8]) -> Option<Self> {
        let save = |shell, from: usize, to: usize, body: &[u8]| {
            is_body(body).then(|| Self {
                shell,
                head: b.get(..from).unwrap_or_default().to_vec(),
                tail: b.get(to..).unwrap_or_default().to_vec(),
                body: body.to_vec(),
            })
        };
        if b.starts_with(b"BM") {
            let n = u32::from_le_bytes(*b.get(2..)?.first_chunk()?) as usize;
            return save(Shell::Bmp, n, b.len(), b.get(n..)?);
        }
        if b.starts_with(PNG) {
            let (at, data) = png_chunk(b)?;
            return save(Shell::Png, at, at + data.len() + 12, data);
        }
        if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
            let (from, to) = jpeg_segments(b)?;
            let mut body = Vec::new();
            let mut at = from;
            while at < to {
                let n = usize::from(u16::from_be_bytes(*b.get(at + 2..)?.first_chunk()?));
                body.extend(unstuff(b.get(at + 4..at + 2 + n)?));
                at += 2 + n;
            }
            return save(Shell::Jpeg, from, to, &body);
        }
        save(Shell::Plain, 0, b.len(), b)
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut out = self.head.clone();
        match self.shell {
            Shell::Plain | Shell::Bmp => out.extend(&self.body),
            Shell::Png => {
                let mut crc = flate2::Crc::new();
                crc.update(CHUNK);
                crc.update(&self.body);
                out.extend(u32::try_from(self.body.len())?.to_be_bytes());
                out.extend(CHUNK);
                out.extend(&self.body);
                out.extend(crc.sum().to_be_bytes());
            }
            Shell::Jpeg => {
                for c in self.body.chunks(SEGMENT) {
                    let stuffed: Vec<u8> = c.iter().flat_map(|&c| std::iter::once(c).chain((c == 0xFF).then_some(0))).collect();
                    out.extend([0xFF, 0xEB]);
                    out.extend(u16::try_from(stuffed.len() + 2)?.to_be_bytes());
                    out.extend(stuffed);
                }
            }
        }
        out.extend(&self.tail);
        Ok(out)
    }

    /// 可编辑的文本。
    pub fn to_text(&self) -> Result<String> {
        self.to_text_with(b"")
    }

    /// 带可选 DataPack IV 导出可编辑文本。
    pub fn to_text_with(&self, iv: &[u8]) -> Result<String> {
        if is_datapack(&self.body) { Ok(crate::datapack::Pack::parse(&self.body, iv)?.to_text()) } else { Ok(text::decode(&self.body, None)?.text) }
    }

    /// 文本写回；没改的给 None。
    pub fn with_text(&self, new: &str) -> Result<Option<Self>> {
        self.with_text_with(new, b"")
    }

    /// 带可选 DataPack IV 的文本写回；没改的给 None。
    pub fn with_text_with(&self, new: &str, iv: &[u8]) -> Result<Option<Self>> {
        let body = if is_datapack(&self.body) {
            let parsed = crate::datapack::Pack::from_text(new)?;
            if crate::datapack::Pack::parse(&self.body, iv)? == parsed { None } else { Some(parsed.build(iv)?) }
        } else {
            let old = text::decode(&self.body, None)?;
            if old.text == new { None } else { Some(text::encode(new, old.kind, None)?) }
        };
        Ok(body.map(|body| Self { body, ..self.clone() }))
    }

    /// 缩略图。
    pub fn thumbnail(&self) -> Option<images::Image> {
        match self.shell {
            Shell::Plain => None,
            Shell::Bmp => images::decode(&self.head).ok(),
            Shell::Png | Shell::Jpeg => images::decode(&[self.head.as_slice(), &self.tail].concat()).ok(),
        }
    }

    /// 替换存档外壳缩略图并保持原外壳格式（BMP / PNG / JPEG）；与原缩略图像素一致时返回 `Ok(None)`。
    pub fn with_thumbnail(&self, new_img: &images::Image) -> Result<Option<Self>> {
        if self.thumbnail().as_ref() == Some(new_img) {
            return Ok(None);
        }
        let mut out = self.clone();
        match self.shell {
            Shell::Plain => anyhow::bail!("{}", tr!("纯文本存档不包含缩略图，无法写入缩略图", "plain save has no thumbnail; cannot embed a thumbnail")),
            Shell::Bmp => {
                out.head = images::encode_like(new_img, &self.head)?;
                out.tail.clear();
            }
            Shell::Png => {
                let orig = [self.head.as_slice(), &self.tail].concat();
                let encoded = images::encode_like(new_img, &orig)?;
                anyhow::ensure!(
                    encoded.len() >= 12 && &encoded[encoded.len() - 8..encoded.len() - 4] == b"IEND",
                    "{}",
                    tr!("生成的缩略图 PNG 缺少 IEND 块", "encoded thumbnail PNG is missing IEND")
                );
                let split = encoded.len() - 12;
                out.head = encoded[..split].to_vec();
                out.tail = encoded[split..].to_vec();
            }
            Shell::Jpeg => {
                let buf = image::RgbaImage::from_raw(new_img.width, new_img.height, new_img.rgba.clone())
                    .context(tr!("像素数据和尺寸不匹配", "pixel data does not match the size"))?;
                let mut cur = std::io::Cursor::new(Vec::new());
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cur, 95).encode_image(&image::DynamicImage::ImageRgba8(buf).to_rgb8())?;
                let encoded = cur.into_inner();
                anyhow::ensure!(encoded.starts_with(&[0xFF, 0xD8]), "{}", tr!("生成的缩略图不是合法的 JPEG", "encoded thumbnail is not a valid JPEG"));
                out.head = encoded[..2].to_vec();
                out.tail = encoded[2..].to_vec();
            }
        }
        Ok(Some(out))
    }
}

/// `.cf` / `.cfu`（含内嵌 `TEXT/139`）里的 `名字="值"`：同时支持 `\xNN` / `\xNNNN` 转义与明文字面量（`SysInitImpl.cpp`）。
pub(crate) fn setting(t: &str, name: &str) -> Option<String> {
    let raw = t.lines().filter_map(|l| l.trim().strip_prefix(name)?.strip_prefix("=\"")?.strip_suffix('"')).next_back()?;
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some('x' | 'X')) {
            let _ = chars.next();
            let mut hex = String::new();
            while let Some(&h) = chars.peek() {
                if h.is_ascii_hexdigit() {
                    hex.push(h);
                    let _ = chars.next();
                } else {
                    break;
                }
            }
            if hex.is_empty() {
                return None;
            }
            out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// 引擎设置里的路径记号（引擎源码 SysInitImpl.cpp 的 ApplicationSpecialPath）。
fn expand(path: &str, exe: &Path) -> PathBuf {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut out = path.replace('/', "\\");
    out = out.replace("$(exepath)", &exe.display().to_string());
    if let Some(home) = env("USERPROFILE") {
        out = out.replace("$(personalpath)", &format!("{home}\\Documents"));
        out = out.replace("$(savedgamespath)", &format!("{home}\\Saved Games"));
    }
    if let Some(appdata) = env("APPDATA") {
        out = out.replace("$(appdatapath)", &appdata);
        out = out.replace("$(vistapath)", &appdata);
    }
    PathBuf::from(out)
}

/// 放存档的目录：引擎设置的 `datapath`，游戏目录里的 `savedata`（KAG 的缺省）。只要有的。
pub fn dirs(game: &Game) -> Vec<PathBuf> {
    let mut out = vec![game.root.join("savedata")];
    for e in std::fs::read_dir(&game.root).into_iter().flatten().flatten() {
        let p = e.path();
        if matches!(ext_of(&file_name(&p)).as_str(), "cf" | "cfu")
            && let Ok(b) = std::fs::read(&p)
            && let Some(d) = setting(&String::from_utf8_lossy(&b), "datapath")
        {
            let d = expand(&d, &game.root);
            out.push(if d.is_absolute() { d } else { game.root.join(d) });
        }
    }
    out.retain(|d| d.is_dir());
    out.sort();
    out.dedup();
    out
}

/// 要处理的存档：没写就是各存档目录里的全部。目录读不了、文件读不了都报错。
pub fn list(game: &Game, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let from = if files.is_empty() { dirs(game) } else { files.to_vec() };
    for p in from {
        if p.is_dir() {
            for e in std::fs::read_dir(&p).with_context(|| trf!("无法读取 {}", "cannot read {}", p.display()))? {
                let f = e?.path();
                if f.is_file() && open(&f)?.is_some() {
                    out.push(f);
                }
            }
        } else {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// 读一个文件；不是存档的给 None。
pub fn open(p: &Path) -> Result<Option<Save>> {
    Ok(Save::parse(&crate::fsx::read(p)?))
}

/// 一个存档在工作目录某一类输出里的位置：带上它所在的目录（相对游戏目录；在游戏目录外的写成 `%3Aexternal\<完整路径>`，
/// 真的目录名里不会有 `:`），几个存档目录里同名的存档不会撞。
fn place(file: &Path, root: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = file.parent().with_context(|| trf!("{} 没有所在的目录", "{} has no parent directory", file.display()))?;
    let rel = match parent.strip_prefix(root) {
        Ok(r) => r.to_string_lossy().replace('\\', "/"),
        Err(_) => format!(":external/{}", parent.to_string_lossy().replace('\\', "/")),
    };
    crate::cmd::member_path(Path::new(""), &format!("{rel}/{}{suffix}", file_name(file)))
}

/// 一个存档的文本相对 `save\txt`、`save\wk` 的位置。
fn text_rel(game: &Game, file: &Path) -> Result<PathBuf> {
    place(file, &game.root, ".txt")
}

/// 一个存档导出的文本（原稿）在工作目录的哪里：`save\txt\…\<存档>.txt`。
pub fn text_of(game: &Game, file: &Path) -> Result<PathBuf> {
    Ok(Text::Save.txt().under(&game.work).join(text_rel(game, file)?))
}

/// 一个存档的工作稿：`save\wk\…\<存档>.txt`（界面里改存档存到这里，压回读这里）。
pub fn work_of(game: &Game, file: &Path) -> Result<PathBuf> {
    Ok(Text::Save.wk().under(&game.work).join(text_rel(game, file)?))
}

/// 一个存档工作稿缩略图：`save\wk\…\<存档>.png`。
pub fn work_thumbnail_of(game: &Game, file: &Path) -> Result<PathBuf> {
    Ok(Text::Save.wk().under(&game.work).join(place(file, &game.root, ".png")?))
}

/// 一个存档写回的输出路径：`save\out\…\<存档>`。
pub fn out_of(game: &Game, file: &Path) -> Result<PathBuf> {
    Ok(SAVE_OUT.under(&game.work).join(place(file, &game.root, "")?))
}

/// 导出：文本和缩略图，写到 `save\txt`（覆盖）。
pub fn export(game: &Game, file: &Path) -> Result<()> {
    let save = open(file)?.with_context(|| trf!("{} 不是存档", "{} is not a save", file.display()))?;
    crate::fsx::write(&text_of(game, file)?, save.to_text_with(&game.datapack_iv)?.as_bytes())?;
    if let Some(i) = save.thumbnail() {
        crate::fsx::write(&Text::Save.txt().under(&game.work).join(place(file, &game.root, ".png")?), &images::to_png(&i)?)?;
    }
    Ok(())
}

/// 准备压回一个存档：校验并编回字节（含 `save\wk` 中修改后的 `<存档>.png` 缩略图）但不落盘，供多存档原子写回复用。
pub fn prepare_import(game: &Game, file: &Path, required: bool, task: &vnab_core::Task) -> Result<Option<(PathBuf, Vec<u8>)>> {
    let rel = text_rel(game, file)?;
    let wk_thumb = work_thumbnail_of(game, file)?;
    let has_text = text_of(game, file)?.exists() || work_of(game, file)?.exists();
    let has_thumb = wk_thumb.is_file();
    if !required && !has_text && !has_thumb {
        return Ok(None);
    }
    let save = open(file)?.with_context(|| trf!("{} 不是存档", "{} is not a save", file.display()))?;
    let mut cur = save.clone();
    let mut changed = false;
    if required || has_text {
        let path = vnab_core::workplace::wk_file(&game.work, Text::Save, &rel, task)?;
        if let Some(updated) = cur.with_text_with(&crate::fsx::read_text(&path)?, &game.datapack_iv)? {
            cur = updated;
            changed = true;
        }
    }
    if has_thumb {
        let img = images::decode(&crate::fsx::read(&wk_thumb)?).with_context(|| wk_thumb.display().to_string())?;
        if let Some(updated) = cur.with_thumbnail(&img)? {
            cur = updated;
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    let out = SAVE_OUT.under(&game.work).join(place(file, &game.root, "")?);
    Ok(Some((out, cur.build()?)))
}

/// 工作稿压回，写到 `save\out`；工作稿里没有时先从 `save\txt` 复制一份。`required`：两边都没有时报错，否则给 None
/// （批量压回时没导出过的存档）。没改的给 None。
pub fn import(game: &Game, file: &Path, required: bool, task: &vnab_core::Task) -> Result<Option<PathBuf>> {
    let Some((out, bytes)) = prepare_import(game, file, required, task)? else { return Ok(None) };
    crate::fsx::write(&out, &bytes)?;
    Ok(Some(out))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::datapack::{Header, Pack};
    use crate::psb::Value;

    /// 一个压缩文本的存档。
    pub fn sample(t: &str) -> Vec<u8> {
        text::encode(t, text::Kind::Zlib { bom: false }, None).unwrap()
    }

    fn pack() -> Vec<u8> {
        let value = Value::from_text("{name: \"綾\", list: [1, 2]}").unwrap();
        let header = Header { big_endian: false, lz4: true, crypt: 1, seed: 7, iv: crate::io::utf16_bytes("題") };
        Pack { header, value }.build(b"").unwrap()
    }

    #[test]
    fn every_shell_round_trips() {
        let png = images::to_png(&images::Image { width: 2, height: 1, rgba: vec![9; 8] }).unwrap();
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xDA, 0, 2, 5, 0xFF, 0, 0xFF, 0xD0, 6];
        jpeg.extend([0xFF, 0xFE, 0, 3, 7, 0xFF, 0xD9]);
        let big: Vec<u8> = [vec![0xFE, 0xFE, 2, 0xFF, 0xFE], vec![0xFF; 40000]].concat();
        for body in [sample("(const) %[\n \"a\" => int 1\n]"), pack(), big] {
            let bmp = [b"BM".to_vec(), 6u32.to_le_bytes().to_vec(), body.clone()].concat();
            let (a, b) = (png[..png.len() - 12].to_vec(), png[png.len() - 12..].to_vec());
            let in_png = Save { shell: Shell::Png, head: a, tail: b, body: body.clone() };
            let in_jpeg = Save { shell: Shell::Jpeg, head: jpeg[..18].to_vec(), tail: jpeg[18..].to_vec(), body: body.clone() };
            for s in [Save::parse(&body).unwrap(), Save::parse(&bmp).unwrap(), in_png, in_jpeg] {
                let b = s.build().unwrap();
                let again = Save::parse(&b).unwrap();
                assert_eq!((again.shell, &again.body), (s.shell, &body));
                assert_eq!(again.build().unwrap(), b);
            }
        }
        assert!(Save::parse(&png).is_none() && Save::parse(&jpeg).is_none() && Save::parse(b"hello").is_none() && Save::parse(b"BM").is_none());
        let t = [0xFF, 0xFE].into_iter().chain(crate::io::utf16_bytes("(const) [\r\n]")).collect::<Vec<u8>>();
        assert_eq!(Save::parse(&t).unwrap().to_text().unwrap(), "(const) [\r\n]");
        // UTF-8 BOM 明文存档可识别；UTF-16LE 非 ASCII 字符（低字节恰为 '[' = 0x5B，如 U+4E5B）不误判为存档。
        let utf8 = b"\xEF\xBB\xBF(const) %[\n \"a\" => 1\n]";
        assert!(is_body(utf8) && Save::parse(utf8).is_some());
        let fake_utf16 = [0xFFu8, 0xFE, 0x5B, 0x4E, 0x00, 0x00];
        assert!(!is_body(&fake_utf16) && Save::parse(&fake_utf16).is_none());
    }

    #[test]
    fn values_can_be_edited() {
        for (body, from, to) in [(sample("\"a\" => int 1"), "int 1", "int 20"), (pack(), "綾", "花")] {
            let s = Save::parse(&body).unwrap();
            let t = s.to_text().unwrap();
            assert!(s.with_text(&t).unwrap().is_none());
            let new = s.with_text(&t.replace(from, to)).unwrap().unwrap();
            assert!(Save::parse(&new.build().unwrap()).unwrap().to_text().unwrap().contains(to));
        }
    }

    #[test]
    fn engine_settings() {
        let t = "; x\r\ndatapath=\"\\x24\\x28\\x65\\x78\\x65\\x70\\x61\\x74\\x68\\x29\\x2f\\x30bb\"\r\n";
        assert_eq!(expand(&setting(t, "datapath").unwrap(), Path::new("D:\\g")), Path::new("D:\\g\\セ"));
        assert!(setting(t, "other").is_none());
    }

    /// 两个存档目录里同名的存档：文本、写回的文件不撞。
    #[test]
    fn same_names_in_two_folders() {
        let t = crate::game::tests::make("saves");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let (a, b) = (t.0.join("savedata").join("data0000.ksd"), t.0.join("other").join("data0000.ksd"));
        let outside = std::env::temp_dir().join("x").join("data0000.ksd");
        let list = [text_of(&g, &a).unwrap(), text_of(&g, &b).unwrap(), text_of(&g, &outside).unwrap()];
        assert!(list[0] != list[1] && list[1] != list[2] && list[0] != list[2], "{list:?}");
        assert!(list.iter().all(|p| p.starts_with(Text::Save.txt().under(&g.work))));
        for (f, body) in [(&a, "\"a\" => int 1"), (&b, "\"b\" => int 2")] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, sample(body)).unwrap();
            export(&g, f).unwrap();
        }
        assert_ne!(std::fs::read(text_of(&g, &a).unwrap()).unwrap(), std::fs::read(text_of(&g, &b).unwrap()).unwrap());
        assert_eq!(super::list(&g, &[t.0.join("savedata"), t.0.join("other")]).unwrap().len(), 2);
    }

    /// 压回读工作稿：没有时从 save\txt 复制一份，已有的不覆盖；两边都没有时报错（单个）或跳过（批量）。
    #[test]
    fn import_reads_the_working_copy() {
        let t = crate::game::tests::make("savewk");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let f = t.0.join("savedata").join("data0001.ksd");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, sample("\"a\" => int 1")).unwrap();
        let task = vnab_core::Task::silent();
        assert!(import(&g, &f, true, &task).is_err());
        assert!(import(&g, &f, false, &task).unwrap().is_none());
        export(&g, &f).unwrap();
        let wk = work_of(&g, &f).unwrap();
        // 没改：复制到 wk，不写回。
        assert!(import(&g, &f, true, &task).unwrap().is_none());
        assert_eq!(std::fs::read(&wk).unwrap(), std::fs::read(text_of(&g, &f).unwrap()).unwrap());
        // 改了 wk；重新导出（覆盖 txt）不影响 wk。
        let text = std::fs::read_to_string(&wk).unwrap();
        std::fs::write(&wk, text.replace("int 1", "int 7")).unwrap();
        export(&g, &f).unwrap();
        let out = import(&g, &f, true, &task).unwrap().unwrap();
        assert!(out.starts_with(SAVE_OUT.under(&g.work)));
        assert!(Save::parse(&std::fs::read(&out).unwrap()).unwrap().to_text().unwrap().contains("int 7"));
    }

    /// 存档缩略图写回：BMP / PNG / JPEG 三种外壳均可在 `save\wk\<存档>.png` 修改后单独或与文本一同写回。
    #[test]
    fn thumbnail_write_back_for_all_shells() {
        let t = crate::game::tests::make("savethumb");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let body = sample("(const) %[\n \"score\" => int 1\n]");
        let orig_img = images::Image { width: 2, height: 2, rgba: [10, 20, 30, 255].repeat(4) };
        let new_img = images::Image { width: 4, height: 2, rgba: [200, 100, 50, 255].repeat(8) };

        // 1) BMP 外壳
        let mut bmp_cur = std::io::Cursor::new(Vec::new());
        let rgb = image::RgbaImage::from_raw(2, 2, orig_img.rgba.clone()).unwrap();
        image::DynamicImage::ImageRgba8(rgb.clone()).to_rgb8().write_to(&mut bmp_cur, image::ImageFormat::Bmp).unwrap();
        let bmp_save = Save { shell: Shell::Bmp, head: bmp_cur.into_inner(), tail: Vec::new(), body: body.clone() }.build().unwrap();

        // 2) PNG 外壳
        let png_bytes = images::to_png(&orig_img).unwrap();
        let split = png_bytes.len() - 12;
        let png_save = Save { shell: Shell::Png, head: png_bytes[..split].to_vec(), tail: png_bytes[split..].to_vec(), body: body.clone() }.build().unwrap();

        // 3) JPEG 外壳
        let mut jpg_cur = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg_cur, 95).encode_image(&image::DynamicImage::ImageRgba8(rgb).to_rgb8()).unwrap();
        let jpg_bytes = jpg_cur.into_inner();
        let jpg_save = Save { shell: Shell::Jpeg, head: jpg_bytes[..2].to_vec(), tail: jpg_bytes[2..].to_vec(), body: body.clone() }.build().unwrap();

        let task = vnab_core::Task::silent();
        let save_dir = t.0.join("savedata");
        std::fs::create_dir_all(&save_dir).unwrap();
        for (name, bytes, shell) in [("s_bmp.ksd", bmp_save, Shell::Bmp), ("s_png.ksd", png_save, Shell::Png), ("s_jpg.ksd", jpg_save, Shell::Jpeg)] {
            let f = save_dir.join(name);
            std::fs::write(&f, &bytes).unwrap();
            export(&g, &f).unwrap();
            // 只改缩略图（文本不改）也应写回。
            let wk_png = work_thumbnail_of(&g, &f).unwrap();
            crate::fsx::write(&wk_png, &images::to_png(&new_img).unwrap()).unwrap();
            let out = import(&g, &f, true, &task).unwrap().expect(name);
            let parsed = Save::parse(&std::fs::read(&out).unwrap()).unwrap();
            assert_eq!(parsed.shell, shell);
            assert!(parsed.to_text().unwrap().contains("int 1"));
            let thumb = parsed.thumbnail().expect(name);
            assert_eq!((thumb.width, thumb.height), (4, 2));
            if shell != Shell::Jpeg {
                assert_eq!(thumb, new_img);
            }
            // 同时改文本 + 缩略图。
            let wk_txt = work_of(&g, &f).unwrap();
            let txt = std::fs::read_to_string(&wk_txt).unwrap();
            std::fs::write(&wk_txt, txt.replace("int 1", "int 99")).unwrap();
            let out2 = import(&g, &f, true, &task).unwrap().expect(name);
            let parsed2 = Save::parse(&std::fs::read(&out2).unwrap()).unwrap();
            assert!(parsed2.to_text().unwrap().contains("int 99"));
            assert_eq!((parsed2.thumbnail().unwrap().width, parsed2.thumbnail().unwrap().height), (4, 2));
        }
    }

    #[test]
    fn setting_parses_plain_and_escaped_values() {
        assert_eq!(setting("readencoding=\"Shift_JIS\"\r\n", "readencoding").as_deref(), Some("Shift_JIS"));
        assert_eq!(setting("readencoding=\"\\x55\\x54\\x46\\x2d\\x38\"\r\n", "readencoding").as_deref(), Some("UTF-8"));
        assert_eq!(setting("mix=\"A\\x2dZ\"\r\n", "mix").as_deref(), Some("A-Z"));
    }
}
