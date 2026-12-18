//! Type 7 uses native axis-aligned clip rectangles (motionplayer 10044ce0).
use anyhow::{Result, ensure};
use vnab_model::raster::Draw;
pub(super) type Rect = [f64; 4];

pub(super) fn intersect(a: Option<Rect>, b: Rect) -> Rect {
    a.map_or(b, |a| [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])])
}

/// Clip each triangle while interpolating its original texture coordinates.
/// Geometry remains shared by software rendering and any later view transform.
pub(super) fn apply(draw: &mut Draw, rect: Option<Rect>) -> Result<()> {
    let Some(rect) = rect else { return Ok(()) };
    if !rect.iter().all(|n| n.is_finite()) || rect[0] >= rect[2] || rect[1] >= rect[3] {
        draw.points.clear();
        draw.uvs.clear();
        draw.indices.clear();
        return Ok(());
    }
    if draw.points.iter().all(|p| f64::from(p[0]) >= rect[0] && f64::from(p[0]) <= rect[2] && f64::from(p[1]) >= rect[1] && f64::from(p[1]) <= rect[3]) {
        return Ok(());
    }
    let mut points = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    for triangle in draw.indices.chunks_exact(3) {
        let mut polygon: Vec<([f64; 2], [f64; 2])> =
            triangle.iter().map(|&i| (draw.points[i as usize].map(f64::from), draw.uvs[i as usize].map(f64::from))).collect();
        for (axis, bound, greater) in [(0, rect[0], true), (0, rect[2], false), (1, rect[1], true), (1, rect[3], false)] {
            let input = std::mem::take(&mut polygon);
            let Some(mut previous) = input.last().copied() else { break };
            let inside = |p: [f64; 2]| if greater { p[axis] >= bound } else { p[axis] <= bound };
            for current in input {
                if inside(previous.0) != inside(current.0) {
                    let t = (bound - previous.0[axis]) / (current.0[axis] - previous.0[axis]);
                    polygon.push((
                        std::array::from_fn(|a| previous.0[a] + t * (current.0[a] - previous.0[a])),
                        std::array::from_fn(|a| previous.1[a] + t * (current.1[a] - previous.1[a])),
                    ));
                }
                if inside(current.0) {
                    polygon.push(current);
                }
                previous = current;
            }
        }
        if polygon.len() < 3 {
            continue;
        }
        ensure!(points.len() + polygon.len() <= u16::MAX as usize + 1, "clipped mesh exceeds index limit");
        let start = points.len();
        for i in 1..polygon.len() - 1 {
            indices.extend([start as u16, (start + i) as u16, (start + i + 1) as u16]);
        }
        for (p, uv) in polygon {
            points.push(p.map(|v| v as f32));
            uvs.push(uv.map(|v| v as f32));
        }
    }
    draw.points = points;
    draw.uvs = uvs;
    draw.indices = indices;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn quad() -> Draw {
        Draw {
            points: vec![[0., 0.], [8., 0.], [0., 8.], [8., 8.]],
            uvs: vec![[0., 0.], [1., 0.], [0., 1.], [1., 1.]],
            indices: vec![0, 1, 2, 1, 3, 2],
            ..Draw::default()
        }
    }
    #[test]
    fn clips_all_edges_and_interpolates_uv_without_modifying_a_sibling() {
        let sibling = quad();
        let mut clipped = sibling.clone();
        apply(&mut clipped, Some([2., 1., 6., 7.])).unwrap();
        assert!(!clipped.indices.is_empty());
        for (p, uv) in clipped.points.iter().zip(&clipped.uvs) {
            assert!((2.0..=6.0).contains(&p[0]) && (1.0..=7.0).contains(&p[1]));
            assert!((uv[0] - p[0] / 8.).abs() < 1e-6 && (uv[1] - p[1] / 8.).abs() < 1e-6);
        }
        assert_eq!(sibling.indices.len(), 6);
        assert_eq!(sibling.points[0], [0., 0.]);
    }
    #[test]
    fn nested_and_empty_clips_do_not_restore_discarded_geometry() {
        let mut draw = quad();
        let r = intersect(Some([0., 0., 4., 8.]), [2., 2., 7., 6.]);
        assert_eq!(r, [2., 2., 4., 6.]);
        apply(&mut draw, Some(r)).unwrap();
        assert!(draw.points.iter().all(|p| p[0] >= 2. && p[0] <= 4.));
        apply(&mut draw, Some([10., 0., 11., 8.])).unwrap();
        assert!(draw.indices.is_empty() && draw.points.is_empty() && draw.uvs.is_empty());
        for rect in [[4., 0., 2., 8.], [0., 2., 8., 2.]] {
            let mut draw = quad();
            apply(&mut draw, Some(rect)).unwrap();
            assert!(draw.indices.is_empty() && draw.points.is_empty() && draw.uvs.is_empty());
        }
    }
}
