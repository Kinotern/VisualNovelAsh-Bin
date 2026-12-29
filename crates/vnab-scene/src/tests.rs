use super::*;
use std::collections::HashMap;
use vnab_core::{Task, scene::*};
struct Textures(HashMap<String, Texture>);
impl Source for Textures {
    fn sample(&self, _: Request, _: &Task) -> anyhow::Result<Sample> {
        unreachable!()
    }
    fn texture(&self, key: &str, _: &Task) -> anyhow::Result<Texture> {
        let t = &self.0[key];
        Ok(Texture { frame: t.frame.clone(), sampling: t.sampling })
    }
}
fn fixtures() -> Textures {
    let mut textures = HashMap::new();
    for (key, phase) in [("main", 0), ("mask", 1)] {
        let mut pixels = vec![];
        for y in 0..8 {
            for x in 0..8 {
                pixels.extend_from_slice(&[x * 31, y * 31, 127, ((u16::from(x) * 29 + u16::from(y) * 11 + phase * 53) % 256) as u8]);
            }
        }
        textures.insert(key.into(), Texture { frame: rgba(8, 8, pixels), sampling: Sampling { linear: true, wrap: [Wrap::Repeat, Wrap::Clamp] } });
    }
    Textures(textures)
}
#[test]
fn request_validation_and_draw_limit() {
    assert!(Request { inputs: Vec::new(), time: f64::NAN, seed: 0 }.check().is_err());
    assert!(Request { inputs: Vec::new(), time: -1., seed: 1 }.check().is_err());
    assert!(Request { inputs: Vec::new(), time: 1., seed: 1 }.check().is_ok());
}
#[cfg(windows)]
#[test]
#[ignore = "requires D3D11 (hardware or WARP)"]
fn dx11_bounded_720p_timing() -> anyhow::Result<()> {
    let source = fixtures();
    let mut gpu = Renderer::new([1280, 720], 1280)?;
    let task = Task::silent();
    let mut list = Sample {
        opaque: false,
        wait: None,
        draws: vec![
            Draw { texture: "main".into(), matrix: [160., 0., 0., 90., 0., 0.], color: [1.; 4], mask: None, blend: Blend::Over },
            Draw {
                texture: "main".into(),
                matrix: [160., 0., 0., 90., 0., 0.],
                color: [1., 0., 0., 1.],
                mask: Some(Mask { texture: "mask".into(), t: 0., uv: [0., 0.], invert: 0. }),
                blend: Blend::Add,
            },
        ],
    };
    let start = std::time::Instant::now();
    gpu.render(&list, &source, &task)?;
    let first = start.elapsed();
    let mut durations = vec![];
    for i in 0..180 {
        list.draws[1].mask.as_mut().unwrap().t = (i % 60) as f32 / 60.;
        let start = std::time::Instant::now();
        let frame = gpu.render(&list, &source, &task)?;
        std::hint::black_box(frame);
        durations.push(start.elapsed().as_secs_f64() * 1000.)
    }
    durations.sort_by(f64::total_cmp);
    let usage = gpu.cache_usage();
    println!(
        "D3D11 1280x720 two draws, warm first={:.3}ms median={:.3}ms p95={:.3}ms max={:.3}ms cache={} textures {} bytes",
        first.as_secs_f64() * 1000.,
        durations[90],
        durations[171],
        durations[179],
        usage.0,
        usage.1
    );
    anyhow::ensure!(usage == (2, 512), "cache grew with animation length");
    Ok(())
}
#[cfg(windows)]
#[test]
#[ignore = "requires D3D11 (hardware or WARP)"]
fn dx11_matches_recovered_shader_reference() -> anyhow::Result<()> {
    let source = fixtures();
    let mut gpu = Renderer::new([32, 24], 32)?;
    for invert in [0., 1.] {
        for time in [0., 0.1, 0.4, 0.9] {
            let draw = Draw {
                texture: "main".into(),
                matrix: [4., 0., 0., 3., 0., 0.],
                color: [0.7, 0.1, 0.8, 1.],
                mask: Some(Mask { texture: "mask".into(), t: time, uv: [0.19, 0.0], invert }),
                blend: Blend::Add,
            };
            let scene = Sample { opaque: false, wait: None, draws: vec![draw] };
            let task = Task::silent();
            let cpu = reference::render([32, 24], &scene, &source.0, &task)?;
            let rendered = gpu.render(&scene, &source, &task)?;
            // UNORM source-alpha additive quantization is particularly sensitive at
            // near-zero target alpha; compare premultiplied display values.
            let mut worst = 0f32;
            for (a, b) in cpu.pixels.as_chunks::<4>().0.iter().zip(rendered.pixels.as_chunks::<4>().0.iter()) {
                worst = worst.max((a[3] as f32 - b[3] as f32).abs());
                for c in 0..3 {
                    worst = worst.max((a[c] as f32 * a[3] as f32 / 255. - b[c] as f32 * b[3] as f32 / 255.).abs())
                }
            }
            println!("MASK invert={invert} t={time} max premultiplied difference={worst:.3}");
            anyhow::ensure!(worst <= 3., "CPU/GPU recovered Shader mismatch {worst}");
        }
    }
    let scene = Sample {
        opaque: false,
        wait: None,
        draws: vec![Draw { texture: "main".into(), matrix: [4., 0., 0., 3., 0., 0.], color: [1., 1., 1., 0.7], mask: None, blend: Blend::Over }],
    };
    let a = reference::render([32, 24], &scene, &source.0, &Task::silent())?;
    let b = gpu.render(&scene, &source, &Task::silent())?;
    let mut worst = 0f32;
    for (a, b) in a.pixels.as_chunks::<4>().0.iter().zip(b.pixels.as_chunks::<4>().0.iter()) {
        worst = worst.max(a[3].abs_diff(b[3]) as f32);
        for c in 0..3 {
            worst = worst.max((a[c] as f32 * a[3] as f32 / 255. - b[c] as f32 * b[3] as f32 / 255.).abs())
        }
    }
    println!("SPRITE max premultiplied difference={worst:.3}");
    anyhow::ensure!(worst <= 3., "sprite CPU/GPU blend mismatch {worst}");
    Ok(())
}
#[cfg(windows)]
#[test]
#[ignore = "requires D3D11 hardware or WARP"]
fn dx11_shared_grab_matches_reference() -> anyhow::Result<()> {
    let texture = |p: Vec<u8>| Texture { frame: rgba(1, 1, p), sampling: Sampling { linear: false, ..Sampling::default() } };
    let source = Textures(HashMap::from([
        ("base".into(), texture(vec![100, 100, 100, 255])),
        ("light".into(), texture(vec![128, 0, 0, 128])),
        ("shade".into(), texture(vec![200, 200, 200, 128])),
    ]));
    let draw = |name: &str, blend| Draw { texture: name.into(), matrix: [1., 0., 0., 1., 0., 0.], color: [1.; 4], mask: None, blend };
    let sample = Sample { opaque: true, wait: None, draws: vec![draw("base", Blend::Over), draw("light", Blend::GrabDodge), draw("shade", Blend::GrabBurn)] };
    let task = Task::silent();
    let mut gpu = Renderer::new([1, 1], 1)?;
    let actual = gpu.render(&sample, &source, &task)?;
    let expected = reference::render([1, 1], &sample, &source.0, &task)?;
    for (a, b) in actual.pixels.iter().zip(&expected.pixels) {
        assert!(a.abs_diff(*b) <= 2, "GPU={:?} CPU={:?}", actual.pixels, expected.pixels);
    }
    assert_eq!(actual.pixels[3], 255);
    assert!(actual.pixels[0].abs_diff(104) <= 2);
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "requires D3D11; verifies UNORM source clamping before blend"]
fn dx11_grab_unorm_limits() -> anyhow::Result<()> {
    let tex = |value| Texture { frame: rgba(1, 1, vec![value, value, value, 255]), sampling: Sampling::default() };
    let draw = |name: &str, blend| Draw {
        texture: name.into(),
        matrix: [1., 0., 0., 1., 0., 0.],
        color: [1., 1., 1., if name == "base" { 1. } else { 0.5 }],
        mask: None,
        blend,
    };
    let mut renderer = Renderer::new([1, 1], 1)?;
    let task = Task::silent();
    for (base, light, mode, expected) in [(200, 200, Blend::GrabDodge, 228u8), (50, 20, Blend::GrabBurn, 25u8)] {
        let source = Textures(HashMap::from([("base".into(), tex(base)), ("effect".into(), tex(light))]));
        let sample = Sample { opaque: true, wait: None, draws: vec![draw("base", Blend::Over), draw("effect", mode)] };
        // Each source uses fresh keys/content and its own renderer cache.
        renderer = if base == 200 { renderer } else { Renderer::new([1, 1], 1)? };
        let actual = renderer.render(&sample, &source, &task)?;
        println!("UNORM_GRAB base={base} effect={light} actual={:?}", actual.pixels);
        anyhow::ensure!(actual.pixels[0].abs_diff(expected) <= 1, "source blend limit differs");
    }
    Ok(())
}
