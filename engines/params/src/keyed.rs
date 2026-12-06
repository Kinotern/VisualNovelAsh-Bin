//! LINK flag 4：图像像素数据与 params 归档密钥异或。
//!
//! 只变换各已知容器的像素区，头部保持明文。LINK5/6 用“新”密钥走法，LINK3/4
//! 用“旧”走法，后者只认识 BMP 和 AP。别的数据引擎同样直接跳过（BB16 Start.exe 的 446590：依次认 BMP、AP、AN、PL，
//! 都不是就返回），所以原样返回。

use anyhow::{Result, bail};

/// 带偏移的错误：`0x{at:X}：{msg}`。
fn at_err(at: usize, msg: &str) -> anyhow::Error {
    anyhow::anyhow!("0x{at:X}{}{msg}", tr!("：", ": "))
}

fn word(bytes: &[u8], at: usize) -> Result<u16> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| at_err(at, tr!("加密图片的头部字段越界", "encrypted image header field out of bounds")))
}

fn dword(bytes: &[u8], at: usize) -> Result<u32> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| at_err(at, tr!("加密图片的头部字段越界", "encrypted image header field out of bounds")))
}

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or_else(|| at_err(a, tr!("加密图片偏移溢出", "encrypted image offset overflow")))
}

/// width × height × 每像素字节数（文件里存的，或 4）。
fn image_size(bytes: &[u8], at: usize, stored_bpp: bool) -> Result<usize> {
    let width = dword(bytes, at)? as usize;
    let height = dword(bytes, add(at, 4)?)? as usize;
    let bpp = if stored_bpp { dword(bytes, add(at, 8)?)? as usize } else { 4 };
    width.checked_mul(height).and_then(|p| p.checked_mul(bpp)).ok_or_else(|| at_err(at, tr!("加密图片尺寸溢出", "encrypted image size overflow")))
}

/// 新走法：第 `n` 块使用从 `(n*32) % key_len` 开始的密钥字节。
fn xor_new(region: &mut [u8], key: &[u8]) {
    let blocks = region.len() / 32;
    for block in 0..blocks {
        let key_at = (block as u32).wrapping_mul(32) as usize % key.len();
        for (byte, k) in region[block * 32..][..32].iter_mut().zip(&key[key_at..key_at + 32]) {
            *byte ^= k;
        }
    }
    let key_at = (blocks as u32).wrapping_mul(32) as usize % key.len();
    xor_tail(&mut region[blocks * 32..], &key[key_at..]);
}

/// 旧走法：第 `n` 块使用从 `((n*8) % (key_len/32)) * 4` 开始的密钥字节。
fn xor_old(region: &mut [u8], key: &[u8]) {
    let key_blocks = (key.len() / 32) as u32;
    let offset = |block: usize| ((block as u32).wrapping_mul(8) % key_blocks) as usize * 4;
    let blocks = region.len() / 32;
    for block in 0..blocks {
        let key_at = offset(block);
        for (byte, k) in region[block * 32..][..32].iter_mut().zip(&key[key_at..key_at + 32]) {
            *byte ^= k;
        }
    }
    xor_tail(&mut region[blocks * 32..], &key[offset(blocks)..]);
}

/// 不足 32 字节的余量：先按顺序处理完整的 dword，最后 1–3 字节与密钥倒序异或。
fn xor_tail(region: &mut [u8], key: &[u8]) {
    let dwords = region.len() / 4 * 4;
    for (byte, k) in region[..dwords].iter_mut().zip(key) {
        *byte ^= k;
    }
    let tail = region.len() - dwords;
    for index in 0..tail {
        region[dwords + index] ^= key[dwords + tail - 1 - index];
    }
}

fn convert_range(bytes: &mut [u8], at: usize, len: usize, key: &[u8], new: bool) -> Result<()> {
    let region = add(at, len)
        .ok()
        .and_then(|end| bytes.get_mut(at..end))
        .ok_or_else(|| at_err(at, tr!("加密图片的像素区越界", "encrypted image pixel region out of bounds")))?;
    if new {
        xor_new(region, key)
    } else {
        xor_old(region, key)
    }
    Ok(())
}

fn convert_an(bytes: &mut [u8], key: &[u8]) -> Result<()> {
    let version = word(bytes, 2)?;
    if version == 0x3030 || version == 0x3031 {
        let stored_bpp = version == 0x3031;
        let list_count = word(bytes, 20)? as usize;
        let table = add(24, list_count.checked_mul(4).ok_or_else(|| at_err(20, tr!("AN 列表计数溢出", "AN list count overflow")))?)?;
        let mut images = word(bytes, table)?;
        let mut cursor = add(table, 2)?;
        while images > 0 {
            images -= 1;
            let dims = add(cursor, 8)?;
            let size = image_size(bytes, dims, stored_bpp)?;
            let data = add(dims, if stored_bpp { 12 } else { 8 })?;
            convert_range(bytes, data, size, key, true)?;
            cursor = add(data, size)?;
        }
        return Ok(());
    }
    if version != 0x3032 && version != 0x3132 {
        return Err(at_err(2, tr!("不支持的 AN 版本", "unsupported AN version")));
    }

    let mut cursor = 8;
    let mut commands = word(bytes, 4)?;
    while commands > 0 {
        commands -= 1;
        let command = *bytes.get(cursor).ok_or_else(|| at_err(cursor, tr!("AN 命令表被截断", "AN command table truncated")))?;
        cursor += 1;
        let argument = match command {
            0 => 0,
            1 => 8,
            2..=5 => 4,
            _ => return Err(at_err(cursor - 1, tr!("未知的 AN 命令", "unknown AN command"))),
        };
        if add(cursor, argument)? > bytes.len() {
            return Err(at_err(cursor, tr!("AN 命令表被截断", "AN command table truncated")));
        }
        cursor += argument;
    }
    let tables = word(bytes, cursor)? as usize;
    cursor = add(add(cursor, 2)?, tables.checked_mul(8).ok_or_else(|| at_err(cursor, tr!("AN 循环表溢出", "AN loop table overflow")))?)?;
    if cursor > bytes.len() {
        return Err(at_err(cursor, tr!("AN 循环表被截断", "AN loop table truncated")));
    }

    let mut single_picture = false;
    if version == 0x3132 {
        if bytes.get(cursor..cursor + 5) != Some(b"[PIC]") {
            return Err(at_err(cursor, tr!("AN21 缺少 [PIC] 标记", "AN21 is missing the [PIC] marker")));
        }
        cursor += 5;
        let picture_version = word(bytes, cursor)?;
        if picture_version != 0x3030 && picture_version != 0x3031 {
            return Err(at_err(cursor, tr!("不支持的 AN21 [PIC] 版本", "unsupported AN21 [PIC] version")));
        }
        single_picture = picture_version == 0x3031;
        cursor += 2;
    }
    let images = word(bytes, cursor)? as usize;
    let mut record = add(cursor, 18)?;
    for _ in 0..if single_picture { images.min(1) } else { images } {
        let dims = add(record, 8)?;
        let size = image_size(bytes, dims, true)?;
        let data = add(dims, 12)?;
        convert_range(bytes, data, size, key, true)?;
        record = add(data, size)?;
    }
    Ok(())
}

fn convert_pl(bytes: &mut [u8], key: &[u8]) -> Result<()> {
    let version = word(bytes, 2)?;
    if version != 0x3030 && version != 0x3031 {
        return Err(at_err(2, tr!("不支持的 PL 版本", "unsupported PL version")));
    }
    let images = word(bytes, 4)? as usize;
    if images == 0 {
        return Err(at_err(4, tr!("PL 里没有图片", "PL contains no images")));
    }
    let mut record = 22;
    for _ in 0..if version == 0x3031 { 1 } else { images } {
        let dims = add(record, 8)?;
        let size = image_size(bytes, dims, true)?;
        let data = add(dims, 12)?;
        convert_range(bytes, data, size, key, true)?;
        record = add(data, size)?;
    }
    Ok(())
}

/// 就地施加（或撤销，两者相同）flag 4 异或。`link_version` 为 3–6。
pub fn apply(bytes: &mut [u8], key: &[u8], link_version: u8) -> Result<()> {
    if key.is_empty() || !key.len().is_multiple_of(32) {
        bail!("{}", trf!("params 密钥长度 {} 不是 32 的正整数倍", "params key length {} is not a positive multiple of 32", key.len()));
    }
    let new = matches!(link_version, 5 | 6);

    if bytes.len() >= 0x36 && word(bytes, 0)? == 0x4D42 {
        let pixels = dword(bytes, 10)? as usize;
        if pixels > bytes.len() {
            return Err(at_err(10, tr!("BMP 像素偏移越界", "BMP pixel offset out of bounds")));
        }
        let len = bytes.len() - pixels;
        return convert_range(bytes, pixels, len, key, new);
    }
    if bytes.len() >= 2 && word(bytes, 0)? == 0x5041 {
        let version = word(bytes, 2)?;
        let data = if version == 0x322D || version == 0x332D { 24 } else { 12 };
        if data > bytes.len() {
            return Err(at_err(2, tr!("AP 文件头被截断", "AP header truncated")));
        }
        let len = bytes.len() - data;
        return convert_range(bytes, data, len, key, new);
    }
    if !new {
        return Ok(());
    }
    if bytes.len() >= 2 && word(bytes, 0)? == 0x4E41 {
        return convert_an(bytes, key);
    }
    if bytes.len() >= 2 && word(bytes, 0)? == 0x4C50 {
        return convert_pl(bytes, key);
    }
    Ok(())
}
