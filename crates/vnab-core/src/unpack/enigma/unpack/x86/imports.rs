//! Resolve x86 Loader token forwarding slots and import metadata (modern 1-byte & legacy 4-byte flags).
use super::super::{
    config::Configuration,
    extract::Recovered,
    imports::{Import, engine_section, parse_records_with, recovered_read},
};
use crate::unpack::enigma::{
    common::{
        codec,
        idea::Idea,
        io::{take, u32_at},
        pe::Pe,
    },
    devirt::x86::vm,
};
use anyhow::{Context, Result, ensure};
use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};

fn resolve_operand(pe: &Pe<'_>, recovered: &[Recovered], rva: u32) -> Result<u32> {
    let section = pe.section_at(rva).context("import operand outside host sections")?;
    ensure!(section.characteristics & 0x2000_0000 != 0, "import operand outside executable code");
    // An x86 instruction is at most 15 bytes. Its final four bytes must be the
    // absolute memory displacement identified by the decoder, not an immediate
    // or a register-relative address. Prefixes do not change this invariant.
    let mut decoded = false;
    for prefix in 1..=11u32 {
        let Some(start) = rva.checked_sub(prefix).filter(|&start| start >= section.rva) else {
            continue;
        };
        let Ok(bytes) = recovered_read(recovered, start, prefix as usize + 4) else {
            continue;
        };
        let mut decoder = Decoder::with_ip(32, bytes, u64::from(start), DecoderOptions::NONE);
        let instruction = decoder.decode();
        let offsets = decoder.get_constant_offsets(&instruction);
        let supported = match instruction.mnemonic() {
            Mnemonic::Call | Mnemonic::Jmp => instruction.op0_kind() == OpKind::Memory,
            Mnemonic::Mov => instruction.op0_kind() == OpKind::Register && instruction.op1_kind() == OpKind::Memory,
            _ => false,
        };
        if !instruction.is_invalid()
            && supported
            && instruction.len() == bytes.len()
            && instruction.memory_base() == Register::None
            && instruction.memory_index() == Register::None
            && offsets.displacement_offset() == prefix as usize
            && offsets.displacement_size() == 4
        {
            decoded = true;
            break;
        }
    }
    ensure!(decoded, "unsupported import operand at RVA {rva:#x}");
    let operand = u32_at(recovered_read(recovered, rva, 4)?, 0)?;
    let slot = u32::try_from(u64::from(operand).checked_sub(pe.image_base).context("import operand points below image base")?)?;
    ensure!(slot > 0 && slot.is_multiple_of(4), "invalid indirect IAT slot {slot:#x}");
    recovered_read(recovered, slot, 4).context("indirect IAT slot outside recovered sections")?;
    Ok(slot)
}

fn resolve_references(pe: &Pe<'_>, recovered: &[Recovered], references: &[u32]) -> Result<Vec<u32>> {
    if references.first() != Some(&0) {
        return Ok(references.to_vec());
    }
    // A missing serialized IAT slot is followed by code operand RVAs. The
    // recovered FF /2, FF /4, MOV r32,[abs] and MOV EAX,moffs32 operands still
    // contain the original IAT VAs, even when multiple uses share one slot.
    ensure!(references.len() > 1, "missing import operand references");
    let mut operands = BTreeSet::new();
    let mut slots = BTreeSet::new();
    for &rva in &references[1..] {
        ensure!(rva > 0 && operands.insert(rva), "invalid or duplicate import operand RVA {rva:#x}");
        slots.insert(resolve_operand(pe, recovered, rva)?);
    }
    Ok(slots.into_iter().collect())
}

fn resolve_legacy_references(pe: &Pe<'_>, recovered: &[Recovered], references: &[u32]) -> Result<Vec<u32>> {
    // Dword-flag metadata uses the first host section's address fields as
    // pointers to absolute IAT VAs. These are serialized address fixups, not
    // necessarily operands of a particular instruction. Other RVAs are direct
    // IAT slots. Keep this layout rule separate from modern code references.
    let host = pe.sections.first().context("no host sections")?;
    let end = u64::from(host.rva) + u64::from(host.virtual_size.max(host.raw_size));
    references
        .iter()
        .map(|&rva| {
            let slot = if rva >= host.rva && u64::from(rva) < end {
                ensure!(u64::from(rva) + 4 <= end, "legacy import operand crosses host section boundary");
                let operand = u32_at(recovered_read(recovered, rva, 4)?, 0)?;
                u32::try_from(u64::from(operand).checked_sub(pe.image_base).context("legacy import operand below image base")?)?
            } else {
                rva
            };
            ensure!(slot > 0 && slot.is_multiple_of(4), "invalid legacy IAT slot {slot:#x}");
            recovered_read(recovered, slot, 4).context("legacy IAT slot outside recovered sections")?;
            Ok(slot)
        })
        .collect()
}

pub(super) fn recover(pe: &Pe<'_>, config: &Configuration, recovered: &[Recovered]) -> Result<Vec<Import>> {
    ensure!(!pe.is_64, "OEP/IAT reconstruction currently supports x86 only");
    // Packed section headers may mark data as executable. Use the original
    // characteristics from verified descriptors when classifying references.
    let mut original_flags = BTreeMap::new();
    for descriptor in config.descriptors.iter().take_while(|descriptor| descriptor.rva != 0) {
        ensure!(original_flags.insert(descriptor.rva, descriptor.characteristics).is_none(), "duplicate original section flags at RVA {:#x}", descriptor.rva);
    }
    let mut original_pe = pe.clone();
    for section in &mut original_pe.sections {
        if let Some(&flags) = original_flags.get(&section.rva) {
            section.characteristics = flags;
        }
    }
    let pe = &original_pe;
    let ctx = config.ctx.as_ref().context("unknown ctx layout")?;
    let layout = config.layout.as_ref().context("unknown Loader layout")?;
    let image = config.loader.as_ref().context("no Loader")?;
    let tokens = vm::Tokens::parse(image)?;
    let fields = tokens.import_fields(layout.data, layout.entry, ctx.len())?;
    let metadata_rva = u32_at(ctx, layout.data)?.checked_add(u32_at(ctx, fields.descriptor)?).context("import RVA overflow")?;
    let packed_size = u32_at(ctx, fields.descriptor + 4)? as usize;
    let expanded = u32_at(ctx, fields.descriptor + 8)? as usize;
    ensure!(packed_size > 0 && expanded > 0, "empty import stream");
    let key: [u8; 16] = take(ctx, fields.name_key, 16)?.try_into()?;
    let key_length = fields.name_key.checked_sub(1).context("missing import name key length")?;
    ensure!(*ctx.get(key_length).context("import name key length outside context")? >= 16, "short import name key");
    // Legacy dword records include code operand RVAs, null placeholders and
    // repeated uses of the same IAT slot.
    let legacy = fields.flag_size == 4;
    // The constructor clears ctx+4. A registration-check branch XORs its
    // serialized 16-byte key into that buffer. Explore both defined states;
    // complete LZ, record and name validation must establish one result.
    let mut keys = vec![[0; 16]];
    if let Some(at) = fields.license_key {
        let license = take(ctx, at, 16)?.try_into()?;
        if license != keys[0] {
            keys.push(license);
        }
    }
    let cipher = pe.read(metadata_rva, packed_size)?;
    let mut decoded = None;
    let mut errors = Vec::new();
    for buffer_key in keys {
        let result = (|| -> Result<Vec<Import>> {
            let packed = Idea::new(&buffer_key).decrypt(cipher);
            let plain = codec::decompress(&packed, expanded, true)?;
            parse_records_with(&plain, &key, fields.flag_size, false, legacy, |references| {
                if legacy {
                    resolve_legacy_references(pe, recovered, references)
                } else {
                    let slots = resolve_references(pe, recovered, references)?;
                    for &slot in &slots {
                        recovered_read(recovered, slot, 4).context("IAT slot outside recovered sections")?;
                    }
                    Ok(slots)
                }
            })
        })();
        match result {
            Ok(symbols) => {
                ensure!(decoded.is_none(), "ambiguous import key branch");
                decoded = Some(symbols);
            }
            Err(e) => errors.push(e.to_string()),
        }
    }
    let mut symbols = decoded.with_context(|| format!("Loader import key branches failed: {}", errors.join("; ")))?;
    let engine = engine_section(pe, image)?;
    let engine_va = u32::try_from(pe.image_base)?.checked_add(engine.rva).context("engine VA overflow")?;
    let names = tokens.hooks()?;
    let slots: BTreeSet<_> = symbols.iter().map(|s| s.iat_rva).collect();
    let min = *slots.first().context("no IAT slots")?;
    let max = *slots.last().context("no IAT slots")?;
    let mut zeros = BTreeSet::new();
    for slot in (min..=max).step_by(4) {
        let value = u32_at(recovered_read(recovered, slot, 4)?, 0)?;
        if slots.contains(&slot) {
            continue;
        }
        if value == 0 {
            zeros.insert(slot);
            continue;
        }
        let stub = value.checked_sub(engine_va).context("unidentified nonzero IAT gap")?;
        let token = vm::stub_token_at(image, stub, tokens.key, tokens.dispatch)?;
        let (dll, name) = names.get(&token).context("IAT stub is not a registered API Hook")?;
        symbols.push(Import { dll: dll.clone(), name: Some(name.clone()), ordinal: None, iat_rva: slot });
    }
    symbols.sort_by_key(|s| s.iat_rva);
    let mut expected = BTreeSet::new();
    for pair in symbols.windows(2) {
        let next = pair[0].iat_rva.checked_add(4).context("IAT group RVA overflow")?;
        if next != pair[1].iat_rva || !pair[0].dll.eq_ignore_ascii_case(&pair[1].dll) {
            expected.insert(next);
        }
    }
    ensure!(
        expected.is_subset(&zeros),
        "IAT group lacks a zero terminator (flag_size={}, missing={:?})",
        fields.flag_size,
        expected
            .difference(&zeros)
            .take(8)
            .map(|&rva| {
                let val = recovered_read(recovered, rva, 4).and_then(|b| u32_at(b, 0)).unwrap_or(0xDEAD_BEEF);
                let prev = symbols.iter().find(|s| s.iat_rva.checked_add(4) == Some(rva)).map(|s| (&s.dll, &s.name, s.ordinal));
                let next = symbols.iter().find(|s| s.iat_rva == rva).map(|s| (&s.dll, &s.name, s.ordinal));
                format!("rva={rva:#x} val={val:#x} prev={prev:?} at={next:?}")
            })
            .collect::<Vec<_>>()
    );
    // Include and verify the final group's terminating null thunk as well.
    let terminator = max.checked_add(4).context("last IAT terminator RVA overflow")?;
    ensure!(u32_at(recovered_read(recovered, terminator, 4)?, 0)? == 0, "last IAT group lacks a zero terminator");
    Ok(symbols)
}

#[cfg(test)]
#[path = "../../../../../test/enigma/imports.rs"]
mod tests;
