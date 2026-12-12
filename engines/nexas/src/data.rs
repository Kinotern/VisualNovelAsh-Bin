use anyhow::{Context, Result, ensure};
use vnab_core::browse::{Body, Table};

#[derive(Clone)]
pub enum Cell {
    Integer(i32),
    Text(String),
}
impl Cell {
    pub fn int(&self) -> Result<i32> {
        match self {
            Self::Integer(n) => Ok(*n),
            _ => anyhow::bail!("expected integer DAT field"),
        }
    }
    pub fn text(&self) -> Result<&str> {
        match self {
            Self::Text(s) => Ok(s),
            _ => anyhow::bail!("expected string DAT field"),
        }
    }
    fn display(&self) -> String {
        match self {
            Self::Integer(n) => n.to_string(),
            Self::Text(s) => s.clone(),
        }
    }
}

pub struct Data {
    pub types: Vec<u32>,
    pub rows: Vec<Vec<Cell>>,
}
impl Data {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let columns = number(bytes, &mut pos)? as usize;
        ensure!((1..=4096).contains(&columns), "invalid DAT column count");
        let mut types = Vec::with_capacity(columns);
        for _ in 0..columns {
            let ty = number(bytes, &mut pos)?;
            ensure!(matches!(ty, 1 | 2 | 6), "unsupported DAT type {ty}");
            types.push(ty);
        }
        let mut rows = Vec::new();
        while pos < bytes.len() {
            ensure!(rows.len() < 250_000, "too many DAT rows");
            let mut row = Vec::with_capacity(columns);
            for ty in &types {
                row.push(if *ty == 2 {
                    Cell::Integer(number(bytes, &mut pos)? as i32)
                } else {
                    let rest = &bytes[pos..];
                    let end = rest.iter().position(|b| *b == 0).context("unterminated DAT string")?;
                    let text = std::str::from_utf8(&rest[..end]).context("invalid UTF-8 DAT string")?;
                    pos += end + 1;
                    Cell::Text(text.into())
                });
            }
            rows.push(row);
        }
        Ok(Self { types, rows })
    }

    pub fn body(&self, name: &str) -> Body {
        let labels: &[&str] = match name.to_ascii_lowercase().as_str() {
            "stand.dat" => &["类型", "立绘名", "头像", "头像 X", "头像 Y", "SPM", "页", "字段 8", "字段 9"],
            "visual.dat" => &["R", "G", "B", "字段 4", "字段 5", "字段 6", "字段 7", "字段 8", "底图", "差分", "X", "Y", "宽", "高"],
            "packlist.dat" => &["封包名", "标志"],
            _ => &[],
        };
        let columns = self.types.iter().enumerate().map(|(i, t)| labels.get(i).map_or_else(|| format!("{} ({t})", i + 1), |s| (*s).into())).collect();
        let rows: Vec<_> = self.rows.iter().enumerate().map(|(i, row)| (i, row.iter().map(Cell::display).collect::<Vec<_>>())).collect();
        let lines = rows.iter().map(|(_, r)| r.join("\t")).collect();
        Body::text(lines, Some(Table::grid(columns, rows)))
    }
}

fn number(bytes: &[u8], pos: &mut usize) -> Result<u32> {
    let end = pos.checked_add(4).context("DAT offset overflow")?;
    let b = bytes.get(*pos..end).context("truncated DAT field")?;
    *pos = end;
    Ok(u32::from_le_bytes(b.try_into()?))
}

pub fn strings(bytes: &[u8]) -> Body {
    let mut rows = Vec::new();
    let mut start = 0;
    for (end, b) in bytes.iter().enumerate() {
        if *b != 0 {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(&bytes[start..end])
            && s.chars().count() >= 3
            && s.chars().all(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
        {
            rows.push((rows.len(), vec![format!("0x{start:X}"), s.into()]));
        }
        start = end + 1;
    }
    let lines = rows.iter().map(|(_, r)| r.join("\t")).collect();
    Body::text(lines, Some(Table::grid(vec![tr!("偏移", "Offset").into(), tr!("字符串", "String").into()], rows)))
}
