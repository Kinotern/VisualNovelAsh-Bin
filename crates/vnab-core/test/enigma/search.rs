#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::unpack::enigma::{common::crypto, unpack::config::Descriptor};

fn section(index: usize, salt: u32, plain: &[u8]) -> StoredSection {
    let seed = [index as u8 + 17; 16];
    StoredSection {
        descriptor: Descriptor {
            index,
            enabled: true,
            flags: 8,
            packed_size: plain.len(),
            expanded_size: plain.len(),
            rva: 0x1000 * (index as u32 + 1),
            characteristics: 0x40000040,
            seed,
            crc32: crc32fast::hash(plain),
        },
        ciphertext: crypto::decipher(plain, &crypto::section_key(&seed, salt)),
    }
}

fn find_range(sections: &[StoredSection], range: Range<u64>) -> Result<(Option<u32>, u64)> {
    find(sections, &sections[0], range, 3, &Task::silent(), Instant::now())
}

#[test]
fn includes_endpoints_unaligned_lanes_and_scalar_tail() {
    for (salt, range) in [(0, 0..8), (11, 3..12), (4096, 4090..4097), (u32::MAX, UINT32_END - 31..UINT32_END)] {
        let sections = [section(0, salt, b"abcd"), section(1, salt, b"independent section")];
        assert_eq!(find_range(&sections, range).unwrap().0, Some(salt));
    }
}

#[test]
fn rejects_false_probe_hit_and_exhausts_every_candidate() {
    let sections = [section(0, 7, b"a"), section(1, 200, b"independent section")];
    assert_eq!(find_range(&sections, 0..4101).unwrap(), (None, 4101));
}

#[test]
fn validates_ranges_and_worker_count_before_enumeration() {
    let sections = [section(0, 7, b"abcd")];
    assert_eq!(find_range(&sections, 4..4).unwrap(), (None, 0));
    assert!(find_range(&sections, Range { start: 8, end: 4 }).is_err());
    assert!(find_range(&sections, UINT32_END..UINT32_END + 1).is_err());
    assert!(find(&sections, &sections[0], 0..1, 0, &Task::silent(), Instant::now()).is_err());
}

#[test]
fn cancellation_is_an_error_instead_of_an_exhausted_range() {
    let task = Task::silent();
    task.cancel();
    let sections = [section(0, 7, b"abcd")];
    let error = find(&sections, &sections[0], 0..32, 3, &task, Instant::now()).unwrap_err();
    assert!(crate::task::is_cancelled(&error));
}

#[test]
fn crc_match_still_requires_strict_lz_verification() {
    let mut packed = vec![0x42];
    for i in 0..40u8 {
        packed.push(0);
        packed.extend([i; 8]);
    }
    packed.extend([0xc0, 0]);
    let mut stored = section(0, 12345, &packed);
    stored.descriptor.flags |= 1;
    stored.descriptor.expanded_size = 321;
    let mut sections = [stored, section(1, 12345, b"independent section")];
    assert_eq!(find_range(&sections, 12300..12429).unwrap().0, Some(12345));
    // Both prefix filters and the packed-data CRC still pass, but the declared
    // expanded length is now wrong at the end of the stream.
    sections[0].descriptor.expanded_size += 1;
    assert!(screen_matches(&sections[0], SectionProbe::new(sections[0].descriptor.seed).cipher(12345)));
    assert_eq!(find_range(&sections, 12345..12346).unwrap(), (None, 1));
}
