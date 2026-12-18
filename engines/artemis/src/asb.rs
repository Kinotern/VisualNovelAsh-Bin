//! Bounded decoder for Artemis ASB command streams. No script code is executed.
use anyhow::{Context, Result, ensure};

const HEADER: &[u8] = b"ASB\0\0";
const MAX_RECORDS: usize = 1_000_000;
const MAX_STRING: usize = 1 << 20;
const MAX_ARGS: usize = 4096;

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).context("ASB offset overflow")?;
        let out = self.bytes.get(self.at..end).context("truncated ASB record")?;
        self.at = end;
        Ok(out)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn string(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        ensure!(len <= MAX_STRING, "ASB string exceeds limit");
        let data = self.take(len)?;
        ensure!(self.take(1)? == [0], "ASB string missing NUL terminator");
        Ok(std::str::from_utf8(data).context("ASB string is not UTF-8")?.to_owned())
    }
}

/// Decode commands into readable lines while preserving opaque label values.
pub fn lines(bytes: &[u8]) -> Result<Vec<String>> {
    ensure!(bytes.len() <= 16 << 20, "ASB exceeds preview limit");
    ensure!(bytes.starts_with(HEADER), "invalid ASB header/version");
    let mut r = Reader { bytes, at: HEADER.len() };
    let total = r.u32()? as usize;
    ensure!(total <= MAX_RECORDS, "ASB record count exceeds limit");
    let mut seen = 0usize;
    let mut output = Vec::new();
    while r.at < bytes.len() {
        ensure!(seen < total, "ASB contains more records than declared");
        let label_count = r.u32()? as usize;
        ensure!(label_count <= total - seen, "ASB label count exceeds total records");
        for _ in 0..label_count {
            let label = r.string()?;
            let opaque = r.u32()?;
            output.push(format!("[{label}] ({opaque})"));
            seen += 1;
        }
        ensure!(seen < total, "ASB missing command after labels");
        let command = r.string()?;
        let line = r.u32()?;
        let argc = r.u32()? as usize;
        ensure!(argc <= MAX_ARGS, "ASB argument count exceeds limit");
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            args.push((r.string()?, r.string()?));
        }
        let mut text = format!("{line}: {command}");
        for (key, value) in args {
            text.push_str(&format!(" {key}={value:?}"));
        }
        output.push(text);
        seen += 1;
    }
    ensure!(seen == total, "ASB record count mismatch: declared {total}, parsed {seen}");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put_u32(out: &mut Vec<u8>, n: u32) {
        out.extend_from_slice(&n.to_le_bytes());
    }
    fn put_str(out: &mut Vec<u8>, s: &str) {
        put_u32(out, s.len() as u32);
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }
    fn fixture() -> Vec<u8> {
        let mut b = HEADER.to_vec();
        put_u32(&mut b, 3);
        put_u32(&mut b, 1);
        put_str(&mut b, "start");
        put_u32(&mut b, 77);
        put_str(&mut b, "calllua");
        put_u32(&mut b, 12);
        put_u32(&mut b, 1);
        put_str(&mut b, "function");
        put_str(&mut b, "sv.save");
        put_u32(&mut b, 0);
        put_str(&mut b, "return");
        put_u32(&mut b, 13);
        put_u32(&mut b, 0);
        b
    }
    #[test]
    fn renders_command_labels_and_args() {
        assert_eq!(lines(&fixture()).unwrap(), ["[start] (77)", "12: calllua function=\"sv.save\"", "13: return"]);
    }
    #[test]
    fn rejects_header_count_truncation_and_bad_utf8() {
        let mut b = fixture();
        b[0] = b'X';
        assert!(lines(&b).is_err());
        let mut b = fixture();
        b[5..9].copy_from_slice(&4u32.to_le_bytes());
        assert!(lines(&b).is_err());
        let mut b = fixture();
        b.pop();
        assert!(lines(&b).is_err());
        let mut b = fixture();
        b[17] = 0xff;
        assert!(lines(&b).is_err());
    }
}
