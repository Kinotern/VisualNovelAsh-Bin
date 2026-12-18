//! Native CHTABLE3 image targets, alongside exact registered M2 profiles.
//!
//! cs2 6daf70 takes CSV token0 as the image prefix and the first byte of each
//! following token as slots 0,1,...; 5b4170 skips NUL/'0', and 5b41b2..4203
//! builds prefix + '_' + slot zeroes + choice + extension. Single-token targets
//! take the direct image path at 5b4114..4120. Do not infer a missing PFL alias.
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct ImageCatalog {
    exact: BTreeMap<String, String>,
    layers: BTreeMap<(String, usize, char), String>,
}
fn key(s: &str) -> String {
    s.replace('\\', "/").to_lowercase()
}
impl ImageCatalog {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        for name in names {
            if !name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("hg3") || ext.eq_ignore_ascii_case("hg2")) {
                continue;
            }
            out.exact.entry(key(name)).or_insert_with(|| name.into());
            if let Some((base, slot, choice)) = crate::stand::layer_name(name) {
                // Unlike stand::groups, keep sets with no slot0. Real legacy
                // CHTABLE3 recipes can explicitly hide slot0 and draw slot1+.
                out.layers.entry((key(base), slot, choice)).or_insert_with(|| name.into());
            }
        }
        out
    }
    pub fn has_layer_group(&self, stem: &str) -> bool {
        let base = key(stem);
        self.layers.range((base.clone(), 0, '\0')..).next().is_some_and(|((name, _, _), _)| name == &base)
    }
    fn exact_image(&self, stem: &str) -> Option<&String> {
        self.exact.get(&key(stem)).or_else(|| self.exact.get(&key(&format!("{stem}.hg3")))).or_else(|| self.exact.get(&key(&format!("{stem}.hg2"))))
    }
    /// Actual member names, in native bottom-to-top slot order. Zero means
    /// hidden even in slot0; absent/empty slots never select a default image.
    pub fn layers(&self, tokens: &[String]) -> Result<Vec<String>> {
        self.layers_with_skipped(tokens).map(|(layers, _)| layers)
    }
    /// Native composition skips absent slot members (5b431b / 5b4524),
    /// without substituting another choice. Keep their exact names available
    /// to callers for diagnostics. A missing direct image still fails.
    pub fn layers_with_skipped(&self, tokens: &[String]) -> Result<(Vec<String>, Vec<String>)> {
        let root = tokens.first().context("CHTABLE3 image target has no root token")?;
        if tokens.len() == 1 {
            return Ok((vec![self.exact_image(root).with_context(|| format!("missing CHTABLE3 image {root}"))?.clone()], Vec::new()));
        }
        let base =
            root.rsplit_once('.').filter(|(_, ext)| ext.eq_ignore_ascii_case("hg3") || ext.eq_ignore_ascii_case("hg2")).map_or(root.as_str(), |(stem, _)| stem);
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        for (slot, token) in tokens.iter().skip(1).enumerate() {
            let Some(choice) = token.chars().next() else { continue };
            if choice == '0' {
                continue;
            }
            ensure!(choice.is_ascii_alphanumeric(), "invalid native image choice {token:?} in slot {slot}");
            if let Some(name) = self.layers.get(&(key(base), slot, choice.to_ascii_lowercase())) {
                out.push(name.clone());
            } else {
                skipped.push(format!("{base}_{}{choice}.hg3", "0".repeat(slot)));
            }
        }
        ensure!(!out.is_empty(), "CHTABLE3 image {root} has no visible selected layers");
        Ok((out, skipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tokens(s: &str) -> Vec<String> {
        s.split(',').map(str::to_owned).collect()
    }
    #[test]
    fn native_csv_slots_and_exact_sd_target() -> Result<()> {
        let images = ImageCatalog::new(["StRei02a_0a.hg3", "StRei02a_00b.hg3", "StRei02a_a.hg3", "stSDhonamiS_1A.hg3"]);
        assert_eq!(images.layers(&tokens("StRei02a,0,a,b"))?, ["StRei02a_0a.hg3", "StRei02a_00b.hg3"]);
        assert_eq!(images.layers(&tokens("StRei02a,a,0,b"))?, ["StRei02a_a.hg3", "StRei02a_00b.hg3"]);
        assert_eq!(images.layers(&tokens("stSDhonamiS_1A"))?, ["stSDhonamiS_1A.hg3"]);
        assert!(images.layers(&tokens("StRei02a,0,z")).is_err());
        let (visible, absent) = images.layers_with_skipped(&tokens("StRei02a,0,a,z"))?;
        assert_eq!(visible, ["StRei02a_0a.hg3"]);
        assert_eq!(absent, ["StRei02a_00z.hg3"]);
        assert!(images.layers(&tokens("null")).is_err());
        Ok(())
    }
}
