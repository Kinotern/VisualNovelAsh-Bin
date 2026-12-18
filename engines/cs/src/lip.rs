//! LPD lip data carried in .lpb files. Confirmed loader: Amakano PE
//! 0x493603..0x49364b; record lookup 0x4b6470; shape mapping 0x4a5698.
use anyhow::{Context, Result, ensure};
use vnab_core::browse::Table;

pub struct Record {
    pub frame: u32,
    pub shape: u32,
    pub values: [f32; 6],
}
pub struct Lip {
    pub time_base: u32,
    pub reference: f32,
    pub records: Vec<Record>,
}
impl Lip {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= 20 && bytes.starts_with(b"LPD\0"), "invalid LPD header");
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("bounded LPD word"));
        let (time_base, stride, count, reference) = (word(4), word(8), word(12) as usize, f32::from_bits(word(16)));
        ensure!(time_base > 0 && time_base <= 1000 && stride == 32 && count <= 2_000_000 && reference.is_finite(), "invalid LPD dimensions");
        let length = count.checked_mul(32).and_then(|n| n.checked_add(20)).context("LPD size overflow")?;
        ensure!(bytes.len() == length, "LPD record length mismatch");
        let mut records = Vec::with_capacity(count);
        for index in 0..count {
            let at = 20 + index * 32;
            let record = Record { frame: word(at), shape: word(at + 4), values: std::array::from_fn(|i| f32::from_bits(word(at + 8 + i * 4))) };
            // Real LPB analysis parameters can contain -infinity (0xff800000).
            // They are data for a table, never transform coordinates.
            ensure!(record.values.iter().all(|n| n.is_finite() || *n == f32::NEG_INFINITY), "invalid LPD parameter");
            ensure!(records.last().is_none_or(|previous: &Record| previous.frame < record.frame), "LPD frame indices are not increasing");
            records.push(record);
        }
        Ok(Self { time_base, reference, records })
    }
    pub fn table(&self) -> (Vec<String>, Table) {
        let columns = [tr!("帧序号", "Frame"), tr!("口型编号", "Shape"), "P0", "P1", "P2", "P3", "P4", "P5"].map(str::to_owned).to_vec();
        let mut lines = vec![columns.join("\t")];
        let mut rows = Vec::with_capacity(self.records.len());
        for record in &self.records {
            let mut cells = vec![record.frame.to_string(), record.shape.to_string()];
            cells.extend(record.values.iter().map(|v| format!("{v:.6}")));
            rows.push((lines.len(), cells.clone()));
            lines.push(cells.join("\t"));
        }
        (lines, Table::grid(columns, rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Vec<u8> {
        let mut bytes = b"LPD\0".to_vec();
        for n in [60, 32, 2, (-43f32).to_bits()] {
            bytes.extend(n.to_le_bytes());
        }
        for frame in [0u32, 3] {
            bytes.extend(frame.to_le_bytes());
            bytes.extend(2u32.to_le_bytes());
            for n in [-42f32, -10., 0., 1., 2., 3.] {
                bytes.extend(n.to_le_bytes());
            }
        }
        bytes
    }
    #[test]
    fn lpd_records_are_readable_and_keep_shape_and_parameters() {
        let lip = Lip::parse(&sample()).unwrap();
        assert_eq!((lip.time_base, lip.reference, lip.records[1].frame, lip.records[1].shape), (60, -43., 3, 2));
        let (lines, table) = lip.table();
        assert_eq!(table.rows[1].line, 2);
        assert_eq!(table.rows[1].cells[0], "3");
        assert!(lines[1].contains("-42.000000"));
    }
    #[test]
    fn lpd_rejects_truncation_overflow_nan_and_positive_infinity() {
        let bytes = sample();
        assert!(Lip::parse(&bytes[..bytes.len() - 1]).is_err());
        for (at, n) in [(12, u32::MAX), (8, 0), (28, f32::NAN.to_bits()), (28, f32::INFINITY.to_bits()), (52, 0)] {
            let mut bad = bytes.clone();
            bad[at..at + 4].copy_from_slice(&n.to_le_bytes());
            assert!(Lip::parse(&bad).is_err());
        }
        let mut silence = bytes;
        silence[44..48].copy_from_slice(&f32::NEG_INFINITY.to_bits().to_le_bytes());
        let lip = Lip::parse(&silence).unwrap();
        assert_eq!(lip.records[0].values[4], f32::NEG_INFINITY);
        assert!(lip.table().0[1].contains("-inf"));
    }
}
