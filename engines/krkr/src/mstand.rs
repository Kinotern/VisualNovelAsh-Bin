//! KAGEX 的 E-mote 人物定义；filename 是一组 PSB，dress 将服装/姿势关联到该组。
//! 这里只提取显式依赖，既不执行参数表达式，也不把其他服装的 PSB 混入当前组合。

use anyhow::{Result, ensure};
use vnab_core::inspect::{InspectReport, MetaSection};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dress {
    pub name: String,
    pub pose: String,
    pub files: Vec<String>,
    /// 原始选项/变量文本。值可能是表达式，不能直接当常量运行。
    pub options: Vec<String>,
    pub line: usize,
    /// 行号を持つ filename 定义；診断与多个服装复用同一文件组时保留来源。
    pub files_line: usize,
}

#[derive(Debug, Default)]
pub struct Definition {
    pub dresses: Vec<Dress>,
    /// 未解析的指令仍可从原文阅读，不丢失其存在信息。
    pub other: Vec<(usize, String)>,
}

pub fn parse(text: &str) -> Result<Definition> {
    let mut out = Definition::default();
    let mut files = Vec::new();
    let mut files_line = 0usize;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = line.split('\t').map(str::trim).collect();
        match fields[0] {
            "filename" => {
                let names = fields.get(1).copied().unwrap_or_default();
                ensure!(!names.is_empty(), "mstand line {}: empty filename", i + 1);
                files = names
                    .split(':')
                    .map(|n| {
                        let n = n.trim();
                        ensure!(!n.is_empty(), "mstand line {}: empty model in filename list", i + 1);
                        Ok(if crate::game::ext_of(n).is_empty() { format!("{n}.psb") } else { n.to_owned() })
                    })
                    .collect::<Result<_>>()?;
                files_line = i + 1;
            }
            "dress" => {
                let name = fields.get(1).copied().unwrap_or_default();
                ensure!(!files.is_empty() && !name.is_empty(), "mstand line {}: dress requires filename and name", i + 1);
                out.dresses.push(Dress {
                    name: name.to_owned(),
                    pose: fields.get(2).copied().unwrap_or_default().to_owned(),
                    files: files.clone(),
                    options: fields.iter().skip(3).map(|s| (*s).to_owned()).collect(),
                    line: i + 1,
                    files_line,
                });
            }
            _ => out.other.push((i + 1, line.to_owned())),
        }
    }
    Ok(out)
}

impl Definition {
    pub fn inspect(&self) -> InspectReport {
        let mut report = InspectReport::default();
        let mut section = MetaSection::new("mstand_dependencies", tr!("人物服装与模型依赖", "Character outfits and model dependencies"));
        for dress in &self.dresses {
            let key = format!("{} / {}", dress.name, dress.pose);
            let detail = format!("line {}: {}", dress.line, dress.options.join("\t"));
            section.push_detail(key, dress.files.join(" + "), detail);
        }
        report.push_section(section);
        if !self.other.is_empty() {
            let mut other = MetaSection::new("mstand_other", tr!("其他定义", "Other definitions"));
            for (line, value) in &self.other {
                other.push(line.to_string(), value);
            }
            report.push_section(other);
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outfit_dependencies_keep_order_and_exclude_other_outfits() {
        let d =
            parse("# comment\nfilename\thead:body:timeline.psb\ndress\t制服\t正面\t$hat=1\ndress\t制服\t横\nfilename\tface.psb\ndress\t顔\t正面\noffset\t0,0")
                .unwrap();
        assert_eq!(d.dresses[0].files, ["head.psb", "body.psb", "timeline.psb"]);
        assert_eq!(d.dresses[0].options, ["$hat=1"]);
        assert_eq!(d.dresses[1].files, d.dresses[0].files);
        assert_eq!(d.dresses[2].files, ["face.psb"]);
        assert_eq!(d.other, [(7, "offset\t0,0".into())]);
        assert!(parse("dress\tbad\tfront").is_err());
        assert!(parse("filename\ta::b.psb").is_err());
    }
}
