//! Dispatch bootstrap recovery by the PE machine type.
use crate::unpack::enigma::common::{io::u16_at, pe::Pe};
use anyhow::{Context, Result, ensure};

pub(crate) struct Entry {
    pub loader: Option<Vec<u8>>,
    pub metadata: u32,
}

/// Extract the decoded RVA-mapped DLL without section-key search or configuration recovery.
pub(crate) fn extract_runtime(pe: &Pe<'_>) -> Result<Vec<u8>> {
    let runtime = Entry::parse(pe)?.loader.context("input contains no embedded runtime")?;
    let dll = Pe::parse(&runtime)?;
    ensure!(u16_at(&runtime, dll.nt + 22)? & 0x2000 != 0, "runtime has no DLL characteristic");
    ensure!(dll.is_64 == pe.is_64, "runtime architecture differs from its host");
    Ok(runtime)
}

impl Entry {
    pub(super) fn parse(pe: &Pe<'_>) -> Result<Self> {
        if pe.is_64 { super::x64::entry::parse(pe) } else { super::x86::entry::parse(pe) }
    }
}
