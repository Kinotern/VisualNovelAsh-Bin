//! Utage DicingTextures reconstruction, following DicingTextureData.InitVerts.
//! Atlas selection is by the declared texture name, not cell-index bit fields.
use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_core::browse::Frame;
use vnab_unity::Value;

const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_ATLASES: usize = 1024;
const MAX_IMAGES: usize = 10_000;
const MAX_CELLS: usize = 4 * 1024 * 1024;
const MAX_TOTAL_CELLS: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub file_id: i64,
    pub path_id: i64,
}

#[derive(Debug, Clone)]
pub struct ImageSpec {
    pub name: String,
    pub atlas_name: String,
    pub width: u32,
    pub height: u32,
    pub cell_indices: Vec<i32>,
    pub transparent_index: i32,
}

#[derive(Debug, Clone)]
pub struct Spec {
    pub cell_size: u32,
    pub padding: u32,
    pub atlas_textures: Vec<Pointer>,
    pub images: Vec<ImageSpec>,
}

/// The caller resolves only the declared PPtr and supplies its decoded pixels.
/// `name` is the Texture2D m_Name, matching DicingTextures.GetTexture exactly.
pub struct Atlas<'a> {
    pub pointer: Pointer,
    pub name: &'a str,
    pub frame: &'a Frame,
}

fn integer(value: &Value) -> Result<i64> {
    match value {
        Value::Int(n) => Ok(*n),
        Value::UInt(n) => Ok(i64::try_from(*n)?),
        _ => anyhow::bail!("Dicing value must be an integer"),
    }
}
fn number(value: &Value, field: &str) -> Result<i32> {
    i32::try_from(integer(value.get(field).with_context(|| format!("Dicing field missing: {field}"))?)?)
        .with_context(|| format!("Dicing integer out of bounds: {field}"))
}
fn array<'a>(value: &'a Value, field: &str) -> Result<&'a [Value]> {
    match value.get(field) {
        Some(Value::Arr(items)) => Ok(items),
        _ => anyhow::bail!("Dicing array missing: {field}"),
    }
}
fn text(value: &Value, field: &str) -> Result<String> {
    let value = value.get(field).and_then(Value::as_str).with_context(|| format!("Dicing string missing: {field}"))?;
    ensure!(!value.is_empty() && value.len() <= 4096, "Dicing string length out of bounds: {field}");
    Ok(value.to_owned())
}
fn content_side(cell_size: u32, padding: u32) -> Result<u32> {
    ensure!((1..=4096).contains(&cell_size), "Dicing cellSize out of bounds");
    let borders = padding.checked_mul(2).context("Dicing padding overflow")?;
    ensure!(borders < cell_size, "Dicing padding leaves no cell content");
    Ok(cell_size - borders)
}
fn pixel_bytes(width: u32, height: u32) -> Result<usize> {
    ensure!((1..=MAX_DIMENSION).contains(&width) && (1..=MAX_DIMENSION).contains(&height), "Dicing image dimensions out of bounds");
    let pixels = u64::from(width) * u64::from(height);
    ensure!(pixels <= MAX_PIXELS, "Dicing image exceeds 256 MiB RGBA limit");
    Ok(usize::try_from(pixels * 4)?)
}
fn expected_cells(image: &ImageSpec, side: u32) -> Result<usize> {
    pixel_bytes(image.width, image.height)?;
    let count = u64::from(image.width.div_ceil(side)) * u64::from(image.height.div_ceil(side));
    ensure!(count <= MAX_CELLS as u64, "Dicing cell table exceeds display limit");
    Ok(count as usize)
}

pub fn parse(value: &Value) -> Result<Spec> {
    let cell_size = u32::try_from(number(value, "cellSize")?).context("Negative Dicing cellSize")?;
    let padding = u32::try_from(number(value, "padding")?).context("Negative Dicing padding")?;
    let side = content_side(cell_size, padding)?;
    let atlas_values = array(value, "atlasTextures")?;
    ensure!(atlas_values.len() <= MAX_ATLASES, "Too many Dicing atlases");
    let atlas_textures = atlas_values
        .iter()
        .map(|value| -> Result<_> {
            let file_id = integer(value.get("m_FileID").context("Dicing atlas FileID missing")?)?;
            let path_id = integer(value.get("m_PathID").context("Dicing atlas PathID missing")?)?;
            ensure!(file_id >= 0, "Negative Dicing atlas FileID");
            Ok(Pointer { file_id, path_id })
        })
        .collect::<Result<Vec<_>>>()?;
    let entries = array(value, "textureDataList")?;
    ensure!(entries.len() <= MAX_IMAGES, "Too many Dicing images");
    let mut images = Vec::with_capacity(entries.len());
    let mut total_cells = 0usize;
    for entry in entries {
        let mut image = ImageSpec {
            name: text(entry, "name")?,
            atlas_name: text(entry, "atlasName")?,
            width: u32::try_from(number(entry, "width")?).context("Negative Dicing width")?,
            height: u32::try_from(number(entry, "height")?).context("Negative Dicing height")?,
            transparent_index: number(entry, "transparentIndex")?,
            cell_indices: Vec::new(),
        };
        let expected = expected_cells(&image, side)?;
        let cells = array(entry, "cellIndexList")?;
        ensure!(cells.len() == expected, "Dicing image {} needs {expected} cell indices, got {}", image.name, cells.len());
        total_cells = total_cells.checked_add(expected).context("Dicing cell count overflow")?;
        ensure!(total_cells <= MAX_TOTAL_CELLS, "Dicing declaration exceeds total cell limit");
        image.cell_indices = cells
            .iter()
            .map(|cell| -> Result<i32> {
                let cell = i32::try_from(integer(cell)?)?;
                ensure!(cell >= 0 || cell == image.transparent_index, "Dicing image {} has an invalid negative cell index {cell}", image.name);
                Ok(cell)
            })
            .collect::<Result<Vec<_>>>()?;
        images.push(image);
    }
    ensure!(images.is_empty() || atlas_textures.iter().any(|p| p.path_id != 0), "Dicing images have no atlas references");
    Ok(Spec { cell_size, padding, atlas_textures, images })
}

#[cfg(test)]
pub fn reconstruct(spec: &Spec, image_idx: usize, atlases: &[Atlas<'_>], skip_transparent_cells: bool) -> Result<Frame> {
    reconstruct_task(spec, image_idx, atlases, skip_transparent_cells, &Task::silent())
}

pub fn reconstruct_task(spec: &Spec, image_idx: usize, atlases: &[Atlas<'_>], skip_transparent_cells: bool, task: &Task) -> Result<Frame> {
    task.check()?;
    let side = content_side(spec.cell_size, spec.padding)?;
    let image = spec.images.get(image_idx).context("Dicing image index out of bounds")?;
    ensure!(image.cell_indices.len() == expected_cells(image, side)?, "Dicing image cell count mismatch");
    ensure!(spec.atlas_textures.len() <= MAX_ATLASES, "Too many Dicing atlases");
    // GetTexture uses the first non-null entry with a matching Texture2D name.
    // Preserve the declaration's order even if the decoded cache has another order.
    let atlas = spec
        .atlas_textures
        .iter()
        .filter(|p| p.path_id != 0)
        .find_map(|pointer| atlases.iter().find(|atlas| atlas.pointer == *pointer && atlas.name == image.atlas_name))
        .with_context(|| format!("Dicing atlas not supplied: {}", image.atlas_name))?;
    let frame = atlas.frame;
    ensure!(frame.channels == 4 && frame.pixels.len() == pixel_bytes(frame.width, frame.height)?, "Dicing atlas must have complete RGBA pixels");
    let atlas_cols = frame.width.div_ceil(spec.cell_size);
    let dest_cols = image.width.div_ceil(side);
    let mut pixels = vec![0; pixel_bytes(image.width, image.height)?];
    for (cell, &index) in image.cell_indices.iter().enumerate() {
        if cell.is_multiple_of(256) {
            task.check()?;
        }
        if skip_transparent_cells && index == image.transparent_index {
            continue;
        }
        let index = u64::try_from(index).context("Negative non-skipped Dicing cell index")?;
        let dx = (cell as u32 % dest_cols) * side;
        let dy = (cell as u32 / dest_cols) * side;
        let width = side.min(image.width - dx);
        let height = side.min(image.height - dy);
        let sx = (index % u64::from(atlas_cols)) * u64::from(spec.cell_size) + u64::from(spec.padding);
        let sy = (index / u64::from(atlas_cols)) * u64::from(spec.cell_size) + u64::from(spec.padding);
        ensure!(
            sx + u64::from(width) <= u64::from(frame.width) && sy + u64::from(height) <= u64::from(frame.height),
            "Dicing image {} cell {cell} index {index} exceeds atlas bounds",
            image.name
        );
        // InitVerts numbers both rows and UVs from Unity's bottom-left origin.
        // Decoded Frame pixels use top-down rows, including partially filled edges.
        let src_y = frame.height - sy as u32 - height;
        let dst_y = image.height - dy - height;
        for row in 0..height {
            let from = ((src_y + row) as usize * frame.width as usize + sx as usize) * 4;
            let to = ((dst_y + row) as usize * image.width as usize + dx as usize) * 4;
            let bytes = width as usize * 4;
            pixels[to..to + bytes].copy_from_slice(&frame.pixels[from..from + bytes]);
        }
    }
    task.check()?;
    Ok(Frame { width: image.width, height: image.height, channels: 4, pixels, delay_ms: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Pointer = Pointer { file_id: 0, path_id: -7 };
    const B: Pointer = Pointer { file_id: 2, path_id: 19 };
    fn obj(fields: Vec<(&str, Value)>) -> Value {
        Value::Obj(fields.into_iter().map(|(name, value)| (name.to_owned(), value)).collect())
    }
    fn pointer(value: Pointer) -> Value {
        obj(vec![("m_FileID", Value::Int(value.file_id)), ("m_PathID", Value::Int(value.path_id))])
    }
    fn declaration(cells: &[i32], width: i64, height: i64, transparent: i32) -> Value {
        obj(vec![
            ("cellSize", Value::Int(4)),
            ("padding", Value::Int(1)),
            ("atlasTextures", Value::Arr(vec![pointer(A), pointer(B)])),
            (
                "textureDataList",
                Value::Arr(vec![obj(vec![
                    ("name", Value::Str("pose/a".into())),
                    ("atlasName", Value::Str("atlas A".into())),
                    ("width", Value::Int(width)),
                    ("height", Value::Int(height)),
                    ("cellIndexList", Value::Arr(cells.iter().map(|&n| Value::Int(i64::from(n))).collect())),
                    ("transparentIndex", Value::Int(i64::from(transparent))),
                ])]),
            ),
        ])
    }
    fn set_field(value: &mut Value, field: &str, replacement: Value) {
        let Value::Obj(fields) = value else { panic!("object expected") };
        fields.iter_mut().find(|(name, _)| name == field).unwrap().1 = replacement;
    }
    fn atlas(bias: u8) -> Frame {
        let mut frame = Frame { width: 8, height: 8, channels: 4, pixels: vec![99; 8 * 8 * 4], delay_ms: 0 };
        for tile in 0..4u32 {
            let sx = tile % 2 * 4 + 1;
            let sy = tile / 2 * 4 + 1;
            for y in 0..2 {
                for x in 0..2 {
                    let at = ((7 - sy - y) * 8 + sx + x) as usize * 4;
                    frame.pixels[at..at + 4].copy_from_slice(&[bias + (tile * 16 + y * 4 + x) as u8, 10, 20, 255]);
                }
            }
        }
        frame
    }
    fn pixel(frame: &Frame, x: usize, y: usize) -> [u8; 4] {
        let at = (y * frame.width as usize + x) * 4;
        frame.pixels[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn parses_exact_declared_fields_and_preserves_scoped_pointers() -> Result<()> {
        let spec = parse(&declaration(&[0, 1, 2, -1], 3, 3, -1))?;
        assert_eq!(spec.cell_size, 4);
        assert_eq!(spec.padding, 1);
        assert_eq!(spec.atlas_textures, [A, B]);
        assert_eq!(spec.images[0].name, "pose/a");
        assert_eq!(spec.images[0].atlas_name, "atlas A");
        assert_eq!(spec.images[0].cell_indices, [0, 1, 2, -1]);
        Ok(())
    }

    #[test]
    fn reconstructs_repeated_cells_without_padding_or_vertical_flip() -> Result<()> {
        let spec = parse(&declaration(&[1, 1], 4, 2, -1))?;
        let frame = atlas(0);
        let output = reconstruct(&spec, 0, &[Atlas { pointer: A, name: "atlas A", frame: &frame }], true)?;
        assert_eq!((output.width, output.height), (4, 2));
        for (y, values) in [[20, 21, 20, 21], [16, 17, 16, 17]].into_iter().enumerate() {
            for (x, red) in values.into_iter().enumerate() {
                assert_eq!(pixel(&output, x, y), [red, 10, 20, 255]);
            }
        }
        Ok(())
    }

    #[test]
    fn clips_partial_last_column_and_row_and_leaves_declared_transparency_empty() -> Result<()> {
        let spec = parse(&declaration(&[0, 1, 2, -1], 3, 3, -1))?;
        let frame = atlas(0);
        let output = reconstruct(&spec, 0, &[Atlas { pointer: A, name: "atlas A", frame: &frame }], true)?;
        assert_eq!(pixel(&output, 0, 0), [32, 10, 20, 255]);
        assert_eq!(pixel(&output, 1, 0), [33, 10, 20, 255]);
        assert_eq!(pixel(&output, 2, 0), [0; 4]);
        assert_eq!(pixel(&output, 0, 1), [4, 10, 20, 255]);
        assert_eq!(pixel(&output, 2, 1), [20, 10, 20, 255]);
        assert_eq!(pixel(&output, 0, 2), [0, 10, 20, 255]);
        assert_eq!(pixel(&output, 2, 2), [16, 10, 20, 255]);
        Ok(())
    }

    #[test]
    fn selects_one_declared_atlas_by_name_not_index_bits_or_cache_order() -> Result<()> {
        let mut spec = parse(&declaration(&[0], 2, 2, -1))?;
        spec.images.push(ImageSpec { name: "pose/b".into(), atlas_name: "atlas B".into(), ..spec.images[0].clone() });
        let a = atlas(0);
        let b = atlas(100);
        let frames = [Atlas { pointer: B, name: "atlas B", frame: &b }, Atlas { pointer: A, name: "atlas A", frame: &a }];
        assert_eq!(pixel(&reconstruct(&spec, 0, &frames, true)?, 0, 0), [4, 10, 20, 255]);
        assert_eq!(pixel(&reconstruct(&spec, 1, &frames, true)?, 0, 0), [104, 10, 20, 255]);
        let unrelated = [Atlas { pointer: B, name: "atlas A", frame: &b }];
        spec.atlas_textures = vec![A];
        assert!(reconstruct(&spec, 0, &unrelated, true).is_err());
        Ok(())
    }

    #[test]
    fn transparent_index_is_only_skipped_when_requested_and_other_negatives_fail() -> Result<()> {
        let frame = atlas(0);
        let frames = [Atlas { pointer: A, name: "atlas A", frame: &frame }];
        let positive = parse(&declaration(&[2], 2, 2, 2))?;
        assert!(reconstruct(&positive, 0, &frames, true)?.pixels.iter().all(|&v| v == 0));
        assert_eq!(pixel(&reconstruct(&positive, 0, &frames, false)?, 0, 0), [36, 10, 20, 255]);
        let negative = parse(&declaration(&[-1], 2, 2, -1))?;
        assert!(reconstruct(&negative, 0, &frames, false).is_err());
        assert!(parse(&declaration(&[-2], 2, 2, -1)).is_err());
        Ok(())
    }

    #[test]
    fn bounds_checks_reject_bad_dimensions_cells_atlas_ranges_and_truncation() -> Result<()> {
        assert!(parse(&declaration(&[], 2, 2, -1)).is_err());
        assert!(parse(&declaration(&[0], 0, 2, -1)).is_err());
        let mut value = declaration(&[0], 2, 2, -1);
        set_field(&mut value, "cellSize", Value::Int(0));
        assert!(parse(&value).is_err());
        set_field(&mut value, "cellSize", Value::Int(4));
        set_field(&mut value, "padding", Value::Int(2));
        assert!(parse(&value).is_err());
        set_field(&mut value, "padding", Value::Float(1.5));
        assert!(parse(&value).is_err());
        let frame = atlas(0);
        let frames = [Atlas { pointer: A, name: "atlas A", frame: &frame }];
        let out_of_range = parse(&declaration(&[4], 2, 2, -1))?;
        assert!(reconstruct(&out_of_range, 0, &frames, true).is_err());
        let valid = parse(&declaration(&[0], 2, 2, -1))?;
        assert!(reconstruct(&valid, 1, &frames, true).is_err());
        let mut short = atlas(0);
        short.pixels.pop();
        assert!(reconstruct(&valid, 0, &[Atlas { pointer: A, name: "atlas A", frame: &short }], true).is_err());
        let mut partial = atlas(0);
        partial.width = 7;
        partial.pixels.resize(7 * 8 * 4, 0);
        let edge = parse(&declaration(&[1], 1, 2, -1))?;
        assert!(
            reconstruct(&edge, 0, &[Atlas { pointer: A, name: "atlas A", frame: &partial }], true).is_ok(),
            "ceil atlas columns must allow a valid cropped edge"
        );
        Ok(())
    }

    #[test]
    fn cancellation_is_checked_before_canvas_allocation() -> Result<()> {
        let spec = parse(&declaration(&[0], 2, 2, -1))?;
        let task = Task::silent();
        task.cancel();
        let error = reconstruct_task(&spec, 0, &[], true, &task).unwrap_err();
        assert!(error.downcast_ref::<vnab_core::Cancelled>().is_some());
        Ok(())
    }
}
