use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use vnab_core::{
    Task,
    browse::Frame,
    scene::{Blend, Sample, Sampling, Source, Wrap},
};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{Direct3D::Fxc::*, Direct3D::*, Direct3D11::*, Dxgi::Common::*},
    },
    core::{PCSTR, s},
};

struct Uploaded {
    view: ID3D11ShaderResourceView,
    sampler: ID3D11SamplerState,
    size: [u32; 2],
    bytes: usize,
    age: u64,
}
pub struct Renderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    mask: ID3D11PixelShader,
    grab_shader: ID3D11PixelShader,
    grab: ID3D11Texture2D,
    grab_view: ID3D11ShaderResourceView,
    constants: ID3D11Buffer,
    target: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    blend: [ID3D11BlendState; 3],
    raster: ID3D11RasterizerState,
    textures: HashMap<String, Uploaded>,
    bytes: usize,
    age: u64,
    size: [u32; 2],
    canvas: [u32; 2],
}
fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let source = include_bytes!("scene.hlsl");
    let mut code = None;
    let mut errors = None;
    // SAFETY: immutable input lives through compilation; COM owns output blobs.
    unsafe {
        let result =
            D3DCompile(source.as_ptr().cast(), source.len(), None, None, None, entry, target, D3DCOMPILE_ENABLE_STRICTNESS, 0, &mut code, Some(&mut errors));
        if let Err(e) = result {
            let text = errors
                .as_ref()
                .map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize())).into_owned())
                .unwrap_or_default();
            anyhow::bail!("scene shader compilation: {e}: {text}");
        }
        let code = code.context("shader compiler returned no code")?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer().cast(), code.GetBufferSize()).to_vec())
    }
}
fn address(w: Wrap) -> D3D11_TEXTURE_ADDRESS_MODE {
    match w {
        Wrap::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
        Wrap::Clamp => D3D11_TEXTURE_ADDRESS_CLAMP,
        Wrap::Mirror => D3D11_TEXTURE_ADDRESS_MIRROR,
        Wrap::MirrorOnce => D3D11_TEXTURE_ADDRESS_MIRROR_ONCE,
    }
}
impl Renderer {
    #[cfg(test)]
    pub(crate) fn cache_usage(&self) -> (usize, usize) {
        (self.textures.len(), self.bytes)
    }
    pub fn new(canvas: [u32; 2], max: u32) -> Result<Self> {
        static SHADERS: OnceLock<Result<[Vec<u8>; 4], String>> = OnceLock::new();
        let shaders = SHADERS
            .get_or_init(|| {
                (|| -> Result<_> {
                    Ok([
                        compile(s!("vs"), s!("vs_4_0"))?,
                        compile(s!("ps"), s!("ps_4_0"))?,
                        compile(s!("mask"), s!("ps_4_0"))?,
                        compile(s!("grab"), s!("ps_4_0"))?,
                    ])
                })()
                .map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        ensure!(canvas.iter().all(|&n| n > 0 && n <= 8192), "invalid scene canvas");
        let scale = (max.max(1) as f64 / canvas[0].max(canvas[1]) as f64).min(1.);
        let size = canvas.map(|n| (n as f64 * scale).round().max(1.) as u32);
        let mut device = None;
        let mut ctx = None;
        // SAFETY: all device/context operations remain on this render thread.
        unsafe {
            let create = |driver, device: &mut _, ctx: &mut _| {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0]),
                    D3D11_SDK_VERSION,
                    Some(device),
                    None,
                    Some(ctx),
                )
            };
            create(D3D_DRIVER_TYPE_HARDWARE, &mut device, &mut ctx).or_else(|_| create(D3D_DRIVER_TYPE_WARP, &mut device, &mut ctx))?;
            let device = device.context("D3D11 returned no device")?;
            let ctx = ctx.context("D3D11 returned no context")?;
            let mut vertex = None;
            device.CreateVertexShader(&shaders[0], None, Some(&mut vertex))?;
            let mut pixel = None;
            device.CreatePixelShader(&shaders[1], None, Some(&mut pixel))?;
            let mut mask = None;
            device.CreatePixelShader(&shaders[2], None, Some(&mut mask))?;
            let mut grab_shader = None;
            device.CreatePixelShader(&shaders[3], None, Some(&mut grab_shader))?;
            let mut constants = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC { ByteWidth: 80, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() },
                None,
                Some(&mut constants),
            )?;
            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: size[0],
                Height: size[1],
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut target = None;
            device.CreateTexture2D(&desc, None, Some(&mut target))?;
            let target = target.context("no scene target")?;
            let mut rtv = None;
            device.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            let mut grab = None;
            device.CreateTexture2D(&desc, None, Some(&mut grab))?;
            let grab = grab.context("no grab target")?;
            let mut grab_view = None;
            device.CreateShaderResourceView(&grab, None, Some(&mut grab_view))?;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let make_blend = |mode: u8| -> Result<ID3D11BlendState> {
                let mut desc = D3D11_BLEND_DESC::default();
                desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: D3D11_BLEND_SRC_ALPHA,
                    DestBlend: if mode == 1 { D3D11_BLEND_ONE } else { D3D11_BLEND_INV_SRC_ALPHA },
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: if mode != 0 { D3D11_BLEND_SRC_ALPHA } else { D3D11_BLEND_ONE },
                    DestBlendAlpha: if mode == 1 { D3D11_BLEND_ONE } else { D3D11_BLEND_INV_SRC_ALPHA },
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: 15,
                };
                let mut b = None;
                device.CreateBlendState(&desc, Some(&mut b))?;
                b.context("no scene blend state")
            };
            let blend = [make_blend(0)?, make_blend(1)?, make_blend(2)?];
            let mut raster = None;
            device.CreateRasterizerState(
                &D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() },
                Some(&mut raster),
            )?;
            Ok(Self {
                device,
                ctx,
                vertex: vertex.context("no vertex shader")?,
                pixel: pixel.context("no pixel shader")?,
                mask: mask.context("no mask shader")?,
                constants: constants.context("no constants")?,
                grab_shader: grab_shader.context("no grab pixel shader")?,
                grab,
                grab_view: grab_view.context("no grab view")?,
                target,
                staging: staging.context("no staging texture")?,
                rtv: rtv.context("no target view")?,
                raster: raster.context("no rasterizer")?,
                blend,
                textures: HashMap::new(),
                bytes: 0,
                age: 0,
                size,
                canvas,
            })
        }
    }
    fn texture(&mut self, key: &str, source: &dyn Source, keep: &HashSet<&str>, task: &Task) -> Result<()> {
        self.age += 1;
        if let Some(t) = self.textures.get_mut(key) {
            t.age = self.age;
            return Ok(());
        }
        let mut texture = source.texture(key, task)?;
        crate::check_texture(&texture)?;
        // Reconstructed Sprite canvases contain transparent mesh padding. Filter
        // premultiplied colors so that padding cannot bleed another atlas part.
        // AnimatedMask only reads alpha, which is preserved byte-for-byte.
        for p in texture.frame.pixels.as_chunks_mut::<4>().0 {
            for c in 0..3 {
                p[c] = ((u32::from(p[c]) * u32::from(p[3]) + 127) / 255) as u8
            }
        }
        let f = &texture.frame;
        let bytes = f.pixels.len();
        const LIMIT: usize = 256 * 1024 * 1024;
        while self.bytes + bytes > LIMIT {
            let victim = self
                .textures
                .iter()
                .filter(|(k, _)| !keep.contains(k.as_str()))
                .min_by_key(|(_, t)| t.age)
                .map(|(k, _)| k.clone())
                .context("scene working textures exceed 256 MiB")?;
            self.bytes -= self.textures.remove(&victim).context("scene cache victim disappeared")?.bytes;
        }
        // SAFETY: validated RGBA8 dimensions/pitch, immutable upload data.
        unsafe {
            let mut tex = None;
            self.device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: f.width,
                    Height: f.height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                },
                Some(&D3D11_SUBRESOURCE_DATA { pSysMem: f.pixels.as_ptr().cast(), SysMemPitch: f.width * 4, SysMemSlicePitch: 0 }),
                Some(&mut tex),
            )?;
            let mut view = None;
            self.device.CreateShaderResourceView(&tex.context("no uploaded scene texture")?, None, Some(&mut view))?;
            let Sampling { linear, wrap } = texture.sampling;
            let mut sampler = None;
            self.device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: if linear { D3D11_FILTER_MIN_MAG_MIP_LINEAR } else { D3D11_FILTER_MIN_MAG_MIP_POINT },
                    AddressU: address(wrap[0]),
                    AddressV: address(wrap[1]),
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            self.textures.insert(
                key.into(),
                Uploaded {
                    view: view.context("no texture view")?,
                    sampler: sampler.context("no texture sampler")?,
                    size: [f.width, f.height],
                    bytes,
                    age: self.age,
                },
            );
            self.bytes += bytes;
        }
        Ok(())
    }
    pub fn render(&mut self, sample: &Sample, source: &dyn Source, task: &Task) -> Result<Frame> {
        sample.check()?;
        let keep: HashSet<_> = sample.draws.iter().flat_map(|d| std::iter::once(d.texture.as_str()).chain(d.mask.iter().map(|m| m.texture.as_str()))).collect();
        for &key in &keep {
            task.check()?;
            self.texture(key, source, &keep, task)?
        }
        // SAFETY: owned resources and context stay alive for the full submission;
        // staging bytes are copied before Unmap. No mapped pointer escapes.
        unsafe {
            self.ctx.OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
            self.ctx.ClearRenderTargetView(&self.rtv, &[0.; 4]);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: self.size[0] as f32, Height: self.size[1] as f32, MaxDepth: 1., ..Default::default() }]));
            self.ctx.RSSetState(&self.raster);
            self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.ctx.VSSetShader(&self.vertex, None);
            self.ctx.VSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            self.ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            let mut grabbed = false;
            for d in &sample.draws {
                task.check()?;
                let is_grab = matches!(d.blend, Blend::GrabBurn | Blend::GrabDodge);
                if is_grab && !grabbed {
                    self.ctx.PSSetShaderResources(2, Some(&[None]));
                    self.ctx.OMSetRenderTargets(None, None);
                    self.ctx.CopyResource(&self.grab, &self.target);
                    self.ctx.OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
                    self.ctx.PSSetShaderResources(2, Some(&[Some(self.grab_view.clone())]));
                    grabbed = true;
                }
                let tex = &self.textures[&d.texture];
                let alpha = d.mask.as_ref().map(|m| &self.textures[&m.texture]).unwrap_or(tex);
                let [a, b, c, e, x, y] = d.matrix;
                let mut data = [0f32; 20];
                data[..4].copy_from_slice(&[a, b, c, e]);
                data[4..8].copy_from_slice(&[x, y, self.canvas[0] as f32, self.canvas[1] as f32]);
                data[8..10].copy_from_slice(&tex.size.map(|n| n as f32));
                data[12..16].copy_from_slice(&d.color);
                if let Some(m) = &d.mask {
                    data[16..].copy_from_slice(&[m.t, m.invert, m.uv[0], m.uv[1]])
                }
                if is_grab {
                    data[16] = if d.blend == Blend::GrabBurn { 1. } else { 0. };
                }
                self.ctx.UpdateSubresource(&self.constants, 0, None, data.as_ptr().cast(), 0, 0);
                self.ctx.PSSetShader(
                    if is_grab {
                        &self.grab_shader
                    } else if d.mask.is_some() {
                        &self.mask
                    } else {
                        &self.pixel
                    },
                    None,
                );
                self.ctx.PSSetShaderResources(0, Some(&[Some(tex.view.clone()), Some(alpha.view.clone())]));
                self.ctx.PSSetSamplers(0, Some(&[Some(tex.sampler.clone()), Some(alpha.sampler.clone())]));
                self.ctx.OMSetBlendState(&self.blend[if is_grab { 2 } else { usize::from(d.blend == Blend::Add) }], Some(&[0.; 4]), u32::MAX);
                self.ctx.Draw(4, 0);
            }
            self.ctx.PSSetShaderResources(0, Some(&[None, None, None]));
            self.ctx.CopyResource(&self.staging, &self.target);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row = self.size[0] as usize * 4;
            let mut pixels = vec![0; row * self.size[1] as usize];
            for y in 0..self.size[1] as usize {
                pixels[y * row..(y + 1) * row].copy_from_slice(std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize), row))
            }
            self.ctx.Unmap(&self.staging, 0);
            if sample.opaque {
                for p in pixels.as_chunks_mut::<4>().0 {
                    p[3] = 255;
                }
            } else {
                straight_rgba(&mut pixels);
            }
            Ok(crate::rgba(self.size[0], self.size[1], pixels))
        }
    }
}
fn straight_rgba(pixels: &mut [u8]) {
    static TABLE: OnceLock<[[u8; 256]; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| std::array::from_fn(|a| std::array::from_fn(|c| (c * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8)));
    for p in pixels.as_chunks_mut::<4>().0 {
        match p[3] {
            255 => {}
            0 => p[..3].fill(0),
            a => {
                let row = &table[a as usize];
                p[0] = row[p[0] as usize];
                p[1] = row[p[1] as usize];
                p[2] = row[p[2] as usize];
            }
        }
    }
}
