#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

#[test]
fn candidate_validation_keeps_all_hits_and_uint32_max() {
    assert_eq!(checked_hits(vec![u32::MAX, u32::MAX - 2], UINT32_END - 3, UINT32_END).unwrap(), vec![u32::MAX - 2, u32::MAX]);
    assert!(checked_hits(vec![10, 10], 0, 20).is_err());
    assert!(checked_hits(vec![20], 0, 20).is_err());
    assert!(checked_hits(vec![0], 1, 20).is_err());
}

#[test]
fn ffi_struct_layouts_match_d3d11_sdk() {
    use std::mem::size_of;
    assert_eq!(size_of::<BufferDesc>(), 24);
    assert_eq!(size_of::<SrvDesc>(), 24);
    assert_eq!(size_of::<UavDesc>(), 20);
    assert_eq!(size_of::<DispatchConstants>(), 32);
    assert_eq!(size_of::<D3d11Box>(), 24);
    assert_eq!(size_of::<Guid>(), 16);
}
