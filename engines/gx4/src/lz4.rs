//! LZ4 块解压（UnityFS 的块压缩类型 2/3 都是这个格式，LZ4HC 只影响编码不影响解码）。

use anyhow::{bail, Context, Result};

/// 解压单个 LZ4 块到恰好 `out_len` 字节。
pub fn block(src: &[u8], out_len: usize) -> Result<Vec<u8>> {
    let mut out = vec![0u8; out_len];
    let mut ip = 0usize;
    let mut op = 0usize;
    while ip < src.len() {
        let token = src[ip];
        ip += 1;
        // 字面量长度
        let mut lit = usize::from(token >> 4);
        if lit == 15 {
            loop {
                let b = *src.get(ip).context(tr!("LZ4：字面量长度越界", "LZ4: literal length out of bounds"))?;
                ip += 1;
                lit += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        // 复制字面量
        let end = ip.checked_add(lit).context(tr!("LZ4：字面量偏移溢出", "LZ4: literal offset overflow"))?;
        let chunk = src.get(ip..end).context(tr!("LZ4：字面量越界", "LZ4: literal out of bounds"))?;
        let dst = op.checked_add(lit).context(tr!("LZ4：输出偏移溢出", "LZ4: output offset overflow"))?;
        if dst > out_len {
            bail!("{}", trf!("LZ4：输出越界（{dst} > {out_len}）", "LZ4: output out of bounds ({dst} > {out_len})"));
        }
        out[op..dst].copy_from_slice(chunk);
        ip = end;
        op = dst;
        if ip >= src.len() {
            break;
        }
        // 回引
        let lo = *src.get(ip).context(tr!("LZ4：偏移缺失", "LZ4: offset missing"))?;
        let hi = *src.get(ip + 1).context(tr!("LZ4：偏移缺失", "LZ4: offset missing"))?;
        ip += 2;
        let offset = usize::from(lo) | (usize::from(hi) << 8);
        if offset == 0 || offset > op {
            bail!("{}", trf!("LZ4：非法回引 {offset}（已输出 {op}）", "LZ4: invalid back-reference {offset} (output {op})"));
        }
        let mut mlen = usize::from(token & 0x0F) + 4;
        if token & 0x0F == 15 {
            loop {
                let b = *src.get(ip).context(tr!("LZ4：匹配长度越界", "LZ4: match length out of bounds"))?;
                ip += 1;
                mlen += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        let dst = op.checked_add(mlen).context(tr!("LZ4：输出溢出", "LZ4: output overflow"))?;
        if dst > out_len {
            bail!("{}", trf!("LZ4：输出越界（{dst} > {out_len}）", "LZ4: output out of bounds ({dst} > {out_len})"));
        }
        for s in (op - offset..).take(mlen) {
            out[op] = out[s];
            op += 1;
        }
    }
    if op != out_len {
        bail!("{}", trf!("LZ4：解压长度不符（{op} != {out_len}）", "LZ4: decompressed length mismatch ({op} != {out_len})"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手写一段 LZ4 字面量块：`[token=len<<4] literals`。
    fn literal_only(data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        if data.len() < 15 {
            v.push((data.len() as u8) << 4);
        } else {
            v.push(0xF0);
            let mut rest = data.len() - 15;
            while rest >= 255 {
                v.push(255);
                rest -= 255;
            }
            v.push(rest as u8);
        }
        v.extend_from_slice(data);
        v
    }

    #[test]
    fn literal_roundtrip() {
        let data = b"UnityFS hello lz4";
        let comp = literal_only(data);
        assert_eq!(block(&comp, data.len()).unwrap(), data);
    }

    #[test]
    fn back_reference() {
        // "abcd" + (offset=4, len=4) -> "abcdabcd"
        let src = vec![0x40, b'a', b'b', b'c', b'd', 4, 0];
        assert_eq!(block(&src, 8).unwrap(), b"abcdabcd");
    }

    #[test]
    fn rejects_bad_offset() {
        let src = vec![0x10, b'a', 9, 0, 4, 0];
        assert!(block(&src, 5).is_err());
    }
}
