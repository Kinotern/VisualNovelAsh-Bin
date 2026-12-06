//! 查看器导出用的图片处理。

use anyhow::{Result, ensure};
use vnab_core::browse::Frame;

/// 合成好的图必须是完整的 RGBA：通道数是 4、像素正好 宽×高×4 字节；不是就报错，不当透明、不当黑。
fn check_rgba(f: &Frame, what: &str) -> Result<()> {
    let need = (f.width as usize).checked_mul(f.height as usize).and_then(|n| n.checked_mul(4));
    ensure!(
        f.channels == 4 && need == Some(f.pixels.len()),
        "{}",
        vnab_core::trf!(
            "{what}不是完整的 RGBA 图：{}×{}、{} 通道、{} 字节",
            "{what} is not a complete RGBA image: {}×{}, {} channels, {} bytes",
            f.width,
            f.height,
            f.channels,
            f.pixels.len()
        )
    );
    Ok(())
}

/// 裁掉四周全透明的边；整张都透明就原样返回。
pub fn trimmed(f: &Frame) -> Result<Frame> {
    check_rgba(f, vnab_core::tr!("图片", "the picture"))?;
    let (w, h) = (f.width as usize, f.height as usize);
    let alpha = |x: usize, y: usize| f.pixels[(y * w + x) * 4 + 3];
    let clear_row = |y: usize| (0..w).all(|x| alpha(x, y) == 0);
    let clear_col = |x: usize, y0: usize, y1: usize| (y0..y1).all(|y| alpha(x, y) == 0);
    let Some(y0) = (0..h).find(|&y| !clear_row(y)) else { return Ok(f.clone()) };
    let y1 = (0..h).rfind(|&y| !clear_row(y)).map_or(h, |y| y + 1);
    let x0 = (0..w).find(|&x| !clear_col(x, y0, y1)).unwrap_or(0);
    let x1 = (0..w).rfind(|&x| !clear_col(x, y0, y1)).map_or(w, |x| x + 1);
    let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
    for y in y0..y1 {
        pixels.extend_from_slice(&f.pixels[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    Ok(Frame { width: (x1 - x0) as u32, height: (y1 - y0) as u32, channels: 4, pixels, delay_ms: f.delay_ms })
}

/// 把图贴到背景上，结果不透明。“带背景导出”的规则：背景按最近邻缩放到画布大小（见 [`vnab_core::engine::GalleryExport`]）。
/// 背景可以是灰度、RGB、RGBA，但必须完整、不能是空的。
pub fn over_background(f: &Frame, bg: &Frame) -> Result<Frame> {
    check_rgba(f, vnab_core::tr!("图片", "the picture"))?;
    let bg_px = bg.to_rgba()?;
    ensure!(bg.width > 0 && bg.height > 0, "{}", vnab_core::tr!("背景图是空的", "the background image is empty"));
    let (w, h) = (f.width as usize, f.height as usize);
    let (bw, bh) = (bg.width as usize, bg.height as usize);
    let mut pixels = vec![0u8; w * h * 4];
    for y in 0..h {
        let by = y * bh / h;
        for x in 0..w {
            let bx = x * bw / w;
            let at = (y * w + x) * 4;
            let s = &f.pixels[at..at + 4];
            let b = &bg_px[(by * bw + bx) * 4..(by * bw + bx) * 4 + 4];
            let a = u32::from(s[3]);
            let d = &mut pixels[at..at + 4];
            for c in 0..3 {
                d[c] = ((u32::from(s[c]) * a + u32::from(b[c]) * (255 - a)) / 255) as u8;
            }
            d[3] = 255;
        }
    }
    Ok(Frame { width: f.width, height: f.height, channels: 4, pixels, delay_ms: f.delay_ms })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(w: u32, h: u32, px: Vec<u8>) -> Frame {
        Frame { width: w, height: h, channels: 4, pixels: px, delay_ms: 0 }
    }

    #[test]
    fn trims_and_pastes() {
        let mut px = vec![0u8; 3 * 2 * 4];
        px[(3 + 1) * 4..(3 + 1) * 4 + 4].copy_from_slice(&[10, 20, 30, 255]);
        let t = trimmed(&rgba(3, 2, px.clone())).unwrap();
        assert_eq!((t.width, t.height, t.pixels.as_slice()), (1, 1, &[10, 20, 30, 255][..]));
        let bg = Frame { width: 1, height: 1, channels: 3, pixels: vec![1, 2, 3], delay_ms: 0 };
        let o = over_background(&rgba(3, 2, px), &bg).unwrap();
        assert_eq!((&o.pixels[..4], &o.pixels[16..20]), (&[1, 2, 3, 255][..], &[10, 20, 30, 255][..]));
        // 验证 `trimmed` 与 `over_background` 均保留帧延时 `delay_ms`。
        let mut animated = rgba(2, 1, vec![0, 0, 0, 0, 10, 20, 30, 255]);
        animated.delay_ms = 120;
        assert_eq!(trimmed(&animated).unwrap().delay_ms, 120);
        assert_eq!(over_background(&animated, &bg).unwrap().delay_ms, 120);
    }

    #[test]
    fn broken_frames_are_errors() {
        let short = rgba(2, 2, vec![0; 15]);
        assert!(trimmed(&short).is_err());
        let rgb = Frame { width: 1, height: 1, channels: 3, pixels: vec![0; 3], delay_ms: 0 };
        assert!(trimmed(&rgb).is_err());
        let ok = rgba(1, 1, vec![0; 4]);
        assert!(over_background(&ok, &rgba(0, 0, Vec::new())).is_err());
        assert!(over_background(&ok, &Frame { width: 2, height: 1, channels: 3, pixels: vec![0; 5], delay_ms: 0 }).is_err());
        assert!(over_background(&short, &ok).is_err());
    }
}
