use super::*;
use anyhow::{Result, ensure};
use std::io::Write;

#[test]
fn pickle_references_and_reductions_are_inert() -> Result<()> {
    let g = pickle::parse(b"\x80\x02]q\0h\0a.", &Task::silent())?;
    ensure!(g.seq(g.root) == [g.root], "shared/cyclic reference was lost");
    let g = pickle::parse(b"\x80\x02cos\nsystem\nX\x04\0\0\0oops\x85R.", &Task::silent())?;
    ensure!(g.class(g.root) == "os.system");
    ensure!(pickle::parse(b"\x80\x05\x8d\xff\xff\xff\xff\xff\xff\xff\xff", &Task::silent()).is_err());
    ensure!(pickle::parse(b"\x80\x02h\xff.", &Task::silent()).is_err());
    let task = Task::silent();
    task.cancel();
    ensure!(pickle::parse(b"N.", &task).is_err());
    Ok(())
}
fn zip(b: &[u8]) -> Result<Vec<u8>> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(b)?;
    Ok(z.finish()?)
}
#[test]
fn rpa_chunks_and_prefixes_roundtrip() -> Result<()> {
    // {'a.txt': [(40, 5, b'AB'), (43, 2)]}; first dlen includes its prefix.
    let index = b"\x80\x02}X\x05\0\0\0a.txt]K(K\x05C\x02AB\x87aK+K\x02\x86as.";
    let path = std::env::temp_dir().join(format!("vnab-renpy-{}-rpa-test.rpa", std::process::id()));
    let mut data = format!("RPA-3.0 {:016x} 00000000\n", 45).into_bytes();
    data.resize(40, 0);
    data.extend_from_slice(b"CDEFG");
    data.extend(zip(index)?);
    std::fs::write(&path, data)?;
    let result = (|| -> Result<()> {
        let p = archive::Archive::open(&path, &Task::silent())?;
        ensure!(p.entries.len() == 1);
        ensure!(p.read(0, &Task::silent())? == b"ABCDEFG");
        for limit in 0..=8 {
            ensure!(p.read_prefix(0, limit, &Task::silent())? == b"ABCDEFG"[..limit.min(7)]);
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&path);
    result
}

#[test]
fn legacy_bytes_are_text_only_when_valid_utf8() -> Result<()> {
    let g = pickle::parse(b"\x80\x02U\x06\xe4\xb8\xad\xe6\x96\x87.", &Task::silent())?;
    ensure!(g.string(g.root) == Some("中文"));
    let g = pickle::parse(b"\x80\x02U\x02\xff\0.", &Task::silent())?;
    ensure!(g.string(g.root).is_none());
    Ok(())
}

#[test]
fn pickle_state_updates_use_latest_value() -> Result<()> {
    let g = pickle::parse(b"\x80\x02crenpy.atl\nRawMultipurpose\n)\x81}U\x08durationNsU\x08durationK\x03sb.", &Task::silent())?;
    ensure!(g.field(g.root, "duration").and_then(|v| g.integer(v)) == Some(3));
    Ok(())
}
#[test]
fn rpa_versions_keys_and_invalid_ranges() -> Result<()> {
    for (version, key) in [("2.0", 0u32), ("3.0", 0x42424242u32)] {
        let path = std::env::temp_dir().join(format!("vnab-renpy-{}-{version}.rpa", std::process::id()));
        let mut index = b"\x80\x02}X\x05\0\0\0a.txt]J".to_vec();
        index.extend((40 ^ key).to_le_bytes());
        index.push(b'J');
        index.extend((3 ^ key).to_le_bytes());
        index.extend(b"\x86as.");
        let mut data = if version == "2.0" { format!("RPA-2.0 {:016x}\n", 43).into_bytes() } else { format!("RPA-3.0 {:016x} {key:08x}\n", 43).into_bytes() };
        data.resize(40, 0);
        data.extend(b"abc");
        data.extend(zip(&index)?);
        std::fs::write(&path, &data)?;
        let result = (|| -> Result<()> {
            let pack = archive::Archive::open(&path, &Task::silent())?;
            ensure!(pack.read(0, &Task::silent())? == b"abc");
            // A correct pickle with an offset beyond the archive must be rejected.
            let at = index.iter().position(|b| *b == b'J').ok_or_else(|| anyhow::anyhow!("test index"))? + 1;
            index[at..at + 4].copy_from_slice(&(1000 ^ key).to_le_bytes());
            data.truncate(43);
            data.extend(zip(&index)?);
            std::fs::write(&path, &data)?;
            ensure!(archive::Archive::open(&path, &Task::silent()).is_err());
            Ok(())
        })();
        let _ = std::fs::remove_file(path);
        result?;
    }
    Ok(())
}
#[test]
fn rpyc_invalid_offsets_fail() -> Result<()> {
    let mut b = b"RENPY RPC2".to_vec();
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(&u32::MAX.to_le_bytes());
    b.extend_from_slice(&100u32.to_le_bytes());
    b.extend([0; 12]);
    ensure!(script::graph(&b, &Task::silent()).is_err());
    Ok(())
}
