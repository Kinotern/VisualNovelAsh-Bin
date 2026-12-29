//! Readable spreadsheet-backed ScriptableObjects (Utage settings and scenario books).
use vnab_unity::Value;

pub struct Grid {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}
pub fn grids(value: &Value) -> Option<Vec<Grid>> {
    let mut out = Vec::new();
    for field in ["settingList", "importGridList"] {
        let Some(Value::Arr(grids)) = value.get(field) else { continue };
        for grid in grids {
            let name = grid.get("name")?.as_str()?.to_owned();
            let Value::Arr(rows) = grid.get("rows")? else { return None };
            let mut cells = Vec::new();
            for row in rows {
                let Value::Arr(strings) = row.get("strings")? else { return None };
                let mut strings = strings.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()?;
                while strings.last().is_some_and(|v| v.is_empty()) {
                    strings.pop();
                }
                if strings.iter().any(|v| !v.is_empty()) {
                    cells.push(strings);
                }
            }
            out.push(Grid { name, rows: cells });
        }
    }
    (!out.is_empty()).then_some(out)
}
pub fn preview(value: &Value) -> Option<Vec<String>> {
    let grids = grids(value)?;
    let mut lines = Vec::new();
    for grid in grids {
        lines.push(format!("[{}] · {}", grid.name, grid.rows.len()));
        for row in grid.rows {
            lines.push(
                row.iter().map(|v| v.replace('\\', "\\\\").replace('\t', "\\t").replace('\r', "\\r").replace('\n', "\\n")).collect::<Vec<_>>().join("\t"),
            );
        }
        lines.push(String::new());
    }
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_cells_without_interpreting_or_stacking_them() {
        let row = |cells: &[&str]| Value::Obj(vec![("strings".into(), Value::Arr(cells.iter().map(|v| Value::Str((*v).into())).collect()))]);
        let value = Value::Obj(vec![(
            "settingList".into(),
            Value::Arr(vec![Value::Obj(vec![
                ("name".into(), Value::Str("Character".into())),
                ("rows".into(), Value::Arr(vec![row(&["Name", "File"]), row(&["A", "face1.png", "\n\t"]), row(&["", ""])])),
            ])]),
        )]);
        let lines = preview(&value).unwrap_or_default();
        assert_eq!(lines, ["[Character] · 2", "Name\tFile", "A\tface1.png\t\\n\\t", ""]);
        assert!(preview(&Value::Null).is_none());
    }
}
