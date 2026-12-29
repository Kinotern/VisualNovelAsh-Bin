//! Unity logical resource names. Only declared pointers are followed; names are not guessed.
use crate::game::Parsed;
use anyhow::{Context, Result, ensure};
use vnab_unity as unity;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub file_id: i64,
    pub path_id: i64,
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let end = self.at.checked_add(n).context("resource map offset overflow")?;
        let bytes = self.data.get(self.at..end).context("resource map truncated")?;
        self.at = end;
        Ok(bytes)
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn string(&mut self) -> Result<String> {
        let n = self.i32()?;
        ensure!((0..=1_048_576).contains(&n), "resource map string length out of range");
        let value = std::str::from_utf8(self.take(n as usize)?)?.to_owned();
        self.take((4 - self.at % 4) % 4)?;
        Ok(value)
    }
}

/// ResourceManager's m_Container prefix (player build, little-endian PPtr64).
/// Remaining version-specific fields are kept opaque; this is not a full object decoder.
fn manager(data: &[u8]) -> Result<Vec<Entry>> {
    let mut r = Reader { data, at: 0 };
    let count = r.i32()?;
    ensure!((0..=65_536).contains(&count), "resource map count out of range");
    let mut out = Vec::new();
    for _ in 0..count {
        let path = r.string()?;
        let file_id = i64::from(r.i32()?);
        let path_id = i64::from_le_bytes(r.take(8)?.try_into()?);
        ensure!(file_id >= 0, "negative resource file ID");
        out.push(Entry { path, file_id, path_id });
    }
    Ok(out)
}

pub fn entries(parsed: &Parsed) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for object in &parsed.ser.objects {
        let ty = parsed.ser.type_of(object).context("container object type missing")?;
        if !matches!(ty.class_id, unity::class_id::ASSET_BUNDLE | unity::class_id::RESOURCE_MANAGER) {
            continue;
        }
        let raw = parsed.ser.object_bytes(&parsed.data, object)?;
        if let Some(tree) = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)) {
            let value = unity::read_object(tree, raw)?;
            if let Some(unity::Value::Arr(items)) = value.get("m_Container") {
                for item in items {
                    let path = item.get("first").and_then(unity::Value::as_str).context("container name missing")?;
                    let second = item.get("second").context("container pointer missing")?;
                    let pointer = second.get("asset").unwrap_or(second);
                    let file_id = pointer.get("m_FileID").and_then(unity::Value::as_i64).context("container file ID missing")?;
                    let path_id = pointer.get("m_PathID").and_then(unity::Value::as_i64).context("container path ID missing")?;
                    ensure!(file_id >= 0, "negative container file ID");
                    out.push(Entry { path: path.to_owned(), file_id, path_id });
                }
            }
        } else if ty.class_id == unity::class_id::RESOURCE_MANAGER {
            ensure!(parsed.ser.unity_version == "2018.4.19f1", "ResourceManager schema unavailable for {}", parsed.ser.unity_version);
            out.extend(manager(raw)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Vec<u8> {
        let mut b = 1i32.to_le_bytes().to_vec();
        let path = "texture/character/alice";
        b.extend((path.len() as i32).to_le_bytes());
        b.extend(path.as_bytes());
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        b.extend(4i32.to_le_bytes());
        b.extend(1432i64.to_le_bytes());
        b
    }
    #[test]
    fn resource_map_preserves_exact_name_and_external_pointer() -> anyhow::Result<()> {
        let mut b = sample();
        b.extend([7, 8, 9]);
        assert_eq!(manager(&b)?, [Entry { path: "texture/character/alice".into(), file_id: 4, path_id: 1432 }]);
        Ok(())
    }
    #[test]
    fn rejects_truncation_bad_lengths_and_negative_file_ids() -> anyhow::Result<()> {
        let b = sample();
        for n in 0..b.len() {
            assert!(manager(&b[..n]).is_err(), "truncated at {n}");
        }
        assert!(manager(&(-1i32).to_le_bytes()).is_err());
        let mut b = sample();
        let at = b.len() - 12;
        b[at..at + 4].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(manager(&b).is_err());
        Ok(())
    }
}
