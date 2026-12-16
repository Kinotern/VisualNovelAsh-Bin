//! Host-side scene renderer. The Windows backend owns its D3D11 device on the
//! render thread; readback is bounded to one current frame, never an animation.
#[cfg(windows)]
mod dx11;
pub mod reference;
#[cfg(test)]
mod tests;
use anyhow::{Result, ensure};
#[cfg(windows)]
pub use dx11::Renderer;
use vnab_core::{browse::Frame, scene::Texture};

pub fn check_texture(t: &Texture) -> Result<()> {
    let f = &t.frame;
    ensure!(f.channels == 4 && f.width > 0 && f.height > 0 && f.width <= 8192 && f.height <= 8192, "invalid scene RGBA texture");
    ensure!(f.pixels.len() == f.width as usize * f.height as usize * 4, "scene pixel size mismatch");
    Ok(())
}
pub fn rgba(width: u32, height: u32, pixels: Vec<u8>) -> Frame {
    Frame { width, height, pixels, channels: 4, delay_ms: 0 }
}
