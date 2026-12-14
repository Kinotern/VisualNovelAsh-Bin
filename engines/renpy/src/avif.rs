//! Portable software decode: no GPU or external executable is required.
use anyhow::{Result, ensure};
use avif_decode::Image;
use vnab_core::browse::Frame;

pub fn frame(bytes: &[u8]) -> Result<Frame> {
    let decoded = avif_decode::Decoder::from_avif(bytes)?.to_image()?;
    // High depth values returned by avif-decode span the full 16-bit range.
    let byte = |v: u16| ((u32::from(v) + 128) / 257) as u8;
    let (width, height, pixels) = match decoded {
        Image::Rgb8(im) => {
            let (buf, w, h) = im.into_contiguous_buf();
            (w, h, buf.into_iter().flat_map(|p| [p.r, p.g, p.b, 255]).collect())
        }
        Image::Rgba8(im) => {
            let (buf, w, h) = im.into_contiguous_buf();
            (w, h, buf.into_iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect())
        }
        Image::Rgb16(im) => {
            let (buf, w, h) = im.into_contiguous_buf();
            (w, h, buf.into_iter().flat_map(|p| [byte(p.r), byte(p.g), byte(p.b), 255]).collect())
        }
        Image::Rgba16(im) => {
            let (buf, w, h) = im.into_contiguous_buf();
            (w, h, buf.into_iter().flat_map(|p| [byte(p.r), byte(p.g), byte(p.b), byte(p.a)]).collect())
        }
        Image::Gray8(im) => {
            let (buf, w, h) = im.into_contiguous_buf();
            (w, h, buf.into_iter().flat_map(|p| [p.value(), p.value(), p.value(), 255]).collect())
        }
        Image::Gray16(im) => {
            let (buf, w, h) = im.into_contiguous_buf();
            (w, h, buf.into_iter().flat_map(|p| [byte(p.value()), byte(p.value()), byte(p.value()), 255]).collect())
        }
    };
    ensure!(width <= 32768 && height <= 32768 && width.checked_mul(height).is_some_and(|n| n <= 64 * 1024 * 1024), "AVIF image size limit");
    Ok(Frame { width: width as u32, height: height as u32, channels: 4, pixels, delay_ms: 0 })
}
