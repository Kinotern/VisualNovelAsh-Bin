//! 表情（`exp3.json`）：参数调整项（`Add` / `Multiply` / `Overwrite`）的解析。

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// 表情参数的叠加方式（Cubism `exp3.json` 的 `Blend` 字段，缺省为 `Add`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExpressionBlend {
    #[default]
    Add,
    Multiply,
    Overwrite,
}

/// 表情里的单条参数调整。
#[derive(Debug, Clone, PartialEq)]
pub struct ExpressionParam {
    pub id: String,
    pub value: f32,
    pub blend: ExpressionBlend,
}

/// 解析后的 Live2D 表情（`exp3.json`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Expression {
    pub fade_in: Option<f32>,
    pub fade_out: Option<f32>,
    pub parameters: Vec<ExpressionParam>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExpFile {
    r#type: String,
    #[serde(default)]
    fade_in_time: Option<f32>,
    #[serde(default)]
    fade_out_time: Option<f32>,
    #[serde(default)]
    parameters: Vec<ExpParamFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExpParamFile {
    id: String,
    value: f32,
    #[serde(default)]
    blend: Option<String>,
}

impl Expression {
    /// 解析 `exp3.json` 字节（允许带 UTF-8 BOM）。
    pub fn parse(b: &[u8]) -> Result<Self> {
        let f: ExpFile = super::json(b).context("exp3")?;
        ensure!(!f.r#type.is_empty(), "exp3: empty Type");
        if let Some(v) = f.fade_in_time {
            ensure!(v.is_finite() && v >= 0.0, "exp3: bad FadeInTime {v}");
        }
        if let Some(v) = f.fade_out_time {
            ensure!(v.is_finite() && v >= 0.0, "exp3: bad FadeOutTime {v}");
        }
        let mut parameters = Vec::with_capacity(f.parameters.len());
        for p in f.parameters {
            ensure!(p.value.is_finite(), "exp3: parameter {} has non-finite value {}", p.id, p.value);
            let blend = match p.blend.as_deref() {
                None | Some("Add") => ExpressionBlend::Add,
                Some("Multiply") => ExpressionBlend::Multiply,
                Some("Overwrite") => ExpressionBlend::Overwrite,
                Some(other) => bail!("exp3: parameter {} has unknown Blend {other:?}", p.id),
            };
            parameters.push(ExpressionParam { id: p.id, value: p.value, blend });
        }
        Ok(Self { fade_in: f.fade_in_time, fade_out: f.fade_out_time, parameters })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_expressions_and_rejects_bad_blend() {
        let raw = [
            &b"\xEF\xBB\xBF"[..],
            br#"{"Type":"Live2D Expression","FadeInTime":0.5,"FadeOutTime":0.25,"Parameters":[{"Id":"ParamA","Value":0.5},{"Id":"ParamB","Value":2.0,"Blend":"Multiply"},{"Id":"ParamC","Value":-1.0,"Blend":"Overwrite"}]}"#,
        ]
        .concat();
        let e = Expression::parse(&raw).unwrap();
        assert_eq!((e.fade_in, e.fade_out, e.parameters.len()), (Some(0.5), Some(0.25), 3));
        assert_eq!(e.parameters[0].blend, ExpressionBlend::Add);
        assert_eq!(e.parameters[1].blend, ExpressionBlend::Multiply);
        assert_eq!(e.parameters[2].blend, ExpressionBlend::Overwrite);

        assert!(Expression::parse(br#"{"Type":"Live2D Expression","Parameters":[{"Id":"P","Value":1,"Blend":"Invalid"}]}"#).is_err());
        assert!(Expression::parse(br#"{"Parameters":[]}"#).is_err());
        assert!(Expression::parse(br#"{"Type":"Live2D Expression","FadeInTime":-1.0,"Parameters":[]}"#).is_err());
    }
}
