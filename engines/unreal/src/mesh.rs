//! Windows cooked StaticMesh: render data only, never a BodySetup collision hull.
//! Read the first resident LOD. A streaming/Nanite sidecar isn't a vertex buffer.
use crate::{
    read::{Reader, u},
    zen::Package,
};
use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use vnab_core::{
    Task,
    browse::{Body, Content, Merged, mesh::Mesh},
};

pub fn attach(c: &mut Content, store: &crate::game::Store, pkg: &Package, data: &[u8], task: &Task) -> Result<()> {
    let d = pkg.export("StaticMesh")?.data(data)?;
    let mut mesh = parse(d, task)?;
    let mut palette = crate::material::Palette::default();
    match crate::material::sections(pkg, d, lod_start(d)?, mesh.faces.len()) {
        Ok(slots) => palette.assign(store, &mut mesh, &slots, &[], 0, task)?,
        Err(e) => c.notes.push(format!("StaticMesh: {e:#}")),
    }
    c.notes.extend(palette.errors);
    mesh.textures = palette.textures;
    mesh.check()?;
    let title = format!("StaticMesh · {} {} · {} {}", mesh.vertices.len(), tr!("顶点", "vertices"), mesh.faces.len(), tr!("三角形", "triangles"));
    present(c, mesh, title);
    Ok(())
}
pub fn present(c: &mut Content, mesh: Mesh, mut title: String) {
    title.push_str(&format!(" · {} {}", mesh.textures.len(), tr!("贴图", "textures")));
    if let Body::Text { lines, .. } = &mut c.body {
        for (i, t) in mesh.textures.iter().enumerate() {
            lines.push(format!("UV0 #{i} · {} · {}×{}", t.name, t.width, t.height));
        }
    }
    let original = std::mem::replace(&mut c.body, Body::Mesh(Arc::new(mesh)));
    c.merged = Some(Box::new(Merged { body: original, notes: vec![], info: std::mem::replace(&mut c.info, title) }));
    c.notes.push(tr!("静态预览 · 驻留 LOD · UV0 基色，不含实时着色器", "Static preview · resident LOD · UV0 base color, no live shaders").into());
}
pub fn lod_start(d: &[u8]) -> Result<usize> {
    // The property prefix is variable. Anchor on the cooked strip flags and
    // both copies of the XYZ stride/count, then verify every adjacent stream.
    let start = d.windows(18).take(256 << 10).position(|w| w[..6] == [5, 8, 12, 0, 0, 0] && w[2..10] == w[10..18]).context("resident StaticMesh LOD")? + 2;
    ensure!(start >= 110);
    Ok(start)
}
pub fn parse(d: &[u8], task: &Task) -> Result<Mesh> {
    let start = lod_start(d)?;
    let mut r = Reader(&d[start..]);
    ensure!(r.next()? == 12);
    let n = r.count(Mesh::MAX_VERTICES)?;
    ensure!(n >= 3 && r.next()? == 12 && r.next()? == n);
    let xyz = r.take(12 * n)?;
    ensure!(r.take(2)? == [5, 0]);
    let channels = r.count(8)?;
    ensure!(channels > 0 && r.next()? == n);
    let full_uv = r.count(1)? == 1;
    let tangent = if r.count(1)? == 1 { 16 } else { 8 };
    ensure!(r.next()? == tangent && r.next()? == n);
    r.take(n * tangent)?;
    let uv_size = if full_uv { 8 } else { 4 };
    ensure!(r.next()? == uv_size && r.next()? == n * channels);
    let uv = r.take(n * channels * uv_size)?;
    ensure!(r.take(2)? == [5, 0]);
    let (stride, colors) = (r.next()?, r.next()?);
    if colors != 0 {
        ensure!(stride == 4 && colors == n && r.next()? == 4 && r.next()? == n);
        r.take(n * 4)?;
    }
    // First raw index buffer only: subsequent buffers are not extra faces.
    let wide = r.count(1)? == 1;
    ensure!(r.next()? == 1);
    let step = if wide { 4 } else { 2 };
    let len = r.count(Mesh::MAX_FACES * 3 * step)?;
    ensure!(len > 0 && len.is_multiple_of(step * 3));
    let mut indices = Reader(r.take(len)?);
    let total = len / step;
    // Last section ends exactly at the end of the primary index buffer.
    let first = u(d, start - 110)?;
    let count = u(d, start - 106)?;
    ensure!(first.is_multiple_of(3) && count <= total / 3 && first == total - count * 3 && u(d, start - 98)? < n, "StaticMesh section mismatch");
    let mut vertices = Vec::with_capacity(n);
    for (i, (pos, coords)) in xyz.as_chunks::<12>().0.iter().zip(uv.chunks_exact(uv_size * channels)).enumerate() {
        if i % 4096 == 0 {
            task.check()?;
        }
        let coord = |off| u(pos, off).map(|v| f32::from_bits(v as u32));
        let mut tex = Reader(coords);
        let mut axis = || -> Result<f32> { Ok(if full_uv { f32::from_bits(tex.next()? as u32) } else { half::f16::from_bits(tex.int(2)? as u16).to_f32() }) };
        vertices.push([coord(0)?, coord(4)?, coord(8)?, axis()?, axis()?]);
    }
    let mut faces = Vec::with_capacity(total / 3);
    while !indices.0.is_empty() {
        if faces.len() % 4096 == 0 {
            task.check()?;
        }
        faces.push([indices.int(step)? as u32, indices.int(step)? as u32, indices.int(step)? as u32]);
    }
    let mesh = Mesh { vertices, faces, ..Mesh::default() };
    mesh.check()?;
    Ok(mesh)
}
