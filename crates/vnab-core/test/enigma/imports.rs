use super::*;
use crate::unpack::enigma::common::{io::put_u32_at, pe::Section};
use crate::unpack::enigma::unpack::{imports::parse_records, rebuild::import_table};

const NAME_KEY: [u8; 16] = [0x37; 16];

fn encrypted_name(name: &str) -> Vec<u8> {
    let idea = Idea::new(&NAME_KEY);
    let mut result = (name.len() as u16).to_le_bytes().to_vec();
    let mut feedback = idea.encrypt_block(&[0; 8]);
    for chunk in name.as_bytes().chunks(8) {
        if chunk.len() == 8 {
            let mut input = feedback;
            for (byte, &plain) in input.iter_mut().zip(chunk) {
                *byte ^= plain;
            }
            feedback = idea.encrypt_block(&input);
            result.extend_from_slice(&feedback);
        } else {
            let stream = idea.encrypt_block(&feedback);
            result.extend(chunk.iter().zip(stream).map(|(&plain, key)| plain ^ key));
        }
    }
    result
}

fn records(flag_size: usize, entries: &[(&str, &[u32])]) -> Vec<u8> {
    let mut result = Vec::new();
    let flags = |value: u32, out: &mut Vec<u8>| {
        if flag_size == 4 {
            out.extend_from_slice(&value.to_le_bytes());
        } else {
            out.push(value as u8);
        }
    };
    flags(1, &mut result);
    result.extend(encrypted_name("kernel32.dll"));
    for (name, references) in entries {
        flags(4, &mut result);
        result.extend(encrypted_name(name));
        result.extend_from_slice(&(references.len() as u16).to_le_bytes());
        for &rva in *references {
            result.extend_from_slice(&0u32.to_le_bytes());
            result.extend_from_slice(&rva.to_le_bytes());
        }
    }
    flags(u32::MAX, &mut result);
    result
}

fn fixture() -> (Pe<'static>, Vec<Recovered>) {
    let sections = [(0x1000, 0x6000_0020), (0x2000, 0xc000_0040)]
        .into_iter()
        .map(|(rva, characteristics)| Section { rva, virtual_size: 0x100, raw_offset: 0, raw_size: 0x100, characteristics, header_offset: 0 })
        .collect();
    let pe = Pe {
        data: &[],
        nt: 0,
        optional: 0,
        is_64: false,
        entry: 0x1000,
        image_base: 0x400000,
        image_size: 0x3000,
        headers_size: 0x200,
        file_alignment: 0x200,
        sections,
    };
    let recovered = [0x1000, 0x2000].into_iter().map(|rva| Recovered { rva, bytes: vec![0; 0x100] }).collect();
    (pe, recovered)
}

#[test]
fn legacy_placeholders_and_address_fixups_normalize_before_deduplication() -> Result<()> {
    let (pe, mut recovered) = fixture();
    // The supplied legacy layout does not require a specific opcode before
    // these serialized address fields; they may also be unaligned.
    put_u32_at(&mut recovered[0].bytes, 0x11, 0x402000)?;
    put_u32_at(&mut recovered[0].bytes, 0x22, 0x402000)?;
    let stream = records(4, &[("Unused", &[0]), ("GetTickCount", &[0, 0x1011, 0x1022]), ("GetTickCount", &[0x2000])]);
    let symbols = parse_records_with(&stream, &NAME_KEY, 4, false, true, |r| resolve_legacy_references(&pe, &recovered, r))?;
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name.as_deref(), Some("GetTickCount"));
    assert_eq!(symbols[0].iat_rva, 0x2000);
    let rebuilt = import_table(&symbols, 0x3000, false)?;
    assert_ne!(rebuilt.patches[&0x2000], 0);
    assert_eq!(rebuilt.patches[&0x2004], 0);
    Ok(())
}

#[test]
fn legacy_different_apis_cannot_claim_the_same_resolved_slot() -> Result<()> {
    let (pe, mut recovered) = fixture();
    put_u32_at(&mut recovered[0].bytes, 0x11, 0x402000)?;
    let stream = records(4, &[("GetTickCount", &[0x1011]), ("ExitProcess", &[0x2000])]);
    let result = parse_records_with(&stream, &NAME_KEY, 4, false, true, |r| resolve_legacy_references(&pe, &recovered, r));
    assert!(result.is_err());
    Ok(())
}

#[test]
fn legacy_target_checks_do_not_silently_accept_bad_addresses() -> Result<()> {
    let (pe, mut recovered) = fixture();
    for target in [0, 0x400000, 0x402001, 0x402100] {
        put_u32_at(&mut recovered[0].bytes, 0x10, target)?;
        assert!(resolve_legacy_references(&pe, &recovered, &[0x1010]).is_err());
    }
    assert!(resolve_legacy_references(&pe, &recovered, &[0x10fe]).is_err());
    assert!(resolve_legacy_references(&pe, &recovered, &[0x3000]).is_err());
    Ok(())
}

#[test]
fn modern_slots_still_reject_zeros_duplicates_and_unsupported_flag_widths() {
    for references in [&[0][..], &[0x2000, 0x2000][..]] {
        assert!(parse_records(&records(1, &[("GetTickCount", references)]), &NAME_KEY, 1, false).is_err());
    }
    let stream = records(1, &[("GetTickCount", &[0x2000])]);
    assert!(parse_records(&stream, &NAME_KEY, 2, false).is_err());
    assert!(parse_records_with(&stream, &NAME_KEY, 1, false, true, |r| Ok(r.to_vec())).is_err());
    let mut trailing = stream.clone();
    trailing.push(0);
    assert!(parse_records(&trailing, &NAME_KEY, 1, false).is_err());
    assert!(parse_records(&stream[..stream.len() - 1], &NAME_KEY, 1, false).is_err());
}

#[test]
fn modern_missing_slot_is_derived_from_decoded_call_jump_and_load_operands() -> Result<()> {
    let (pe, mut recovered) = fixture();
    let mut references = vec![0];
    for (index, opcode) in [&[0xff, 0x15][..], &[0xff, 0x25][..], &[0xa1][..], &[0x8b, 0x0d][..], &[0x3e, 0xff, 0x15][..]].into_iter().enumerate() {
        let start = index * 16;
        recovered[0].bytes[start..start + opcode.len()].copy_from_slice(opcode);
        put_u32_at(&mut recovered[0].bytes, start + opcode.len(), 0x402000)?;
        references.push(0x1000 + (start + opcode.len()) as u32);
    }
    assert_eq!(resolve_references(&pe, &recovered, &references)?, [0x2000]);
    recovered[0].bytes[..2].copy_from_slice(&[0xff, 0x35]);
    assert!(resolve_references(&pe, &recovered, &[0, 0x1002]).is_err());
    Ok(())
}

#[test]
fn import_builder_rejects_overlaps_missing_terminators_and_conflicting_identity() {
    let import = Import { dll: "kernel32.dll".into(), name: Some("ExitProcess".into()), ordinal: None, iat_rva: 0x2000 };
    assert!(import_table(&[import.clone(), import.clone()], 0x3000, false).is_err());
    let mut next = import.clone();
    next.iat_rva = 0x2004;
    next.dll = "user32.dll".into();
    assert!(import_table(&[import.clone(), next], 0x3000, false).is_err());
    let mut invalid = import;
    invalid.ordinal = Some(1);
    assert!(import_table(&[invalid], 0x3000, false).is_err());
}
