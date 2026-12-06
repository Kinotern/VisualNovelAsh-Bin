#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::unpack::enigma::devirt::x64::lift::Store;

const BASE: u64 = 0x0001_4000_0000;
const RVA: u64 = 0x1234;

fn memory() -> HostMemory<'static> {
    HostMemory { base: BASE, ranges: &[(0, 0x4000)] }
}

fn pointer(arena: &mut Expressions) -> Id {
    let base = arena.intern(Expr::ImageBase);
    let offset = arena.constant(RVA);
    arena.binary(M::Add, base, offset, 64)
}

#[test]
fn propagated_constant_is_relocated_at_load_and_store_only() {
    let mut arena = Expressions::default();
    let address = arena.constant(BASE + RVA);
    let first = Path { conditions: vec![], stores: vec![], assignments: vec![(17, address)], end: End::Next(1) };
    let (_, facts) = rewrite_path(&mut arena, &memory(), &first, &Facts::new()).unwrap();
    let cell = arena.intern(Expr::Cell(17));
    let load = arena.intern(Expr::Load(cell, 64, R::DS, 3));
    let second = Path {
        conditions: vec![],
        stores: vec![Store { address: cell, value: address, width: 64, segment: R::DS, epoch: 3 }],
        assignments: vec![(17 + 1, load), (17 + 2, address)],
        end: End::Next(2),
    };
    let (result, outgoing) = rewrite_path(&mut arena, &memory(), &second, &facts).unwrap();
    let expected = pointer(&mut arena);
    assert_eq!(arena.node(result.assignments[0].1), &Expr::Load(expected, 64, R::DS, 3));
    assert_eq!(result.stores[0].address, expected);
    assert_eq!(result.stores[0].value, address, "a stored scalar must not gain a relocation");
    assert_eq!(result.assignments[1].1, address, "ordinary scalar uses must remain unchanged");
    assert!(!outgoing.contains_key(&(17 + 1)), "a runtime Load must not become an immutable fact");
}

#[test]
fn dynamic_and_already_relocated_pointers_keep_their_identity() {
    let mut arena = Expressions::default();
    let cell = arena.intern(Expr::Cell(17));
    let relocated = pointer(&mut arena);
    let guest = arena.intern(Expr::GuestPointer(relocated));
    let inner = arena.intern(Expr::Load(relocated, 64, R::DS, 0));
    for address in [cell, relocated, guest, inner] {
        let load = arena.intern(Expr::Load(address, 64, R::DS, 7));
        assert_eq!(rewrite(&mut arena, &memory(), load, &Facts::new(), &mut HashMap::new()), load);
    }
}

#[test]
fn segment_offsets_and_outside_ranges_do_not_gain_relocations() {
    let mut arena = Expressions::default();
    let address = arena.constant(BASE + RVA);
    for segment in [R::FS, R::GS] {
        let load = arena.intern(Expr::Load(address, 64, segment, 5));
        assert_eq!(rewrite(&mut arena, &memory(), load, &Facts::new(), &mut HashMap::new()), load);
        let path =
            Path { conditions: vec![], stores: vec![Store { address, value: address, width: 64, segment, epoch: 5 }], assignments: vec![], end: End::Next(1) };
        assert_eq!(rewrite_path(&mut arena, &memory(), &path, &Facts::new()).unwrap().0, path);
    }
    for value in [BASE - 1, BASE + 0x4000, BASE + 0x3fff] {
        let outside = arena.constant(value);
        assert_eq!(memory().address(&mut arena, outside, 64, R::DS), outside);
    }
}

#[test]
fn separate_load_epochs_survive_address_normalization() {
    let mut arena = Expressions::default();
    let address = arena.constant(BASE + RVA);
    let a = arena.intern(Expr::Load(address, 64, R::DS, 0));
    let b = arena.intern(Expr::Load(address, 64, R::DS, 1));
    let mut cache = HashMap::new();
    let a = rewrite(&mut arena, &memory(), a, &Facts::new(), &mut cache);
    let b = rewrite(&mut arena, &memory(), b, &Facts::new(), &mut cache);
    assert_ne!(a, b);
    let expected = pointer(&mut arena);
    assert_eq!(arena.node(a), &Expr::Load(expected, 64, R::DS, 0));
    assert_eq!(arena.node(b), &Expr::Load(expected, 64, R::DS, 1));
}
