use super::super::{
    budget::Budget,
    codegen::{self, Function},
    graph::{Block, End, Path, Start},
    profile::Profile,
    switch::Session,
};
use super::*;
use crate::unpack::enigma::common::io::{put_u32_at, put_u64_at};
use iced_x86::Code;

const BASE: u64 = 0x140000000;
const STACK: u64 = 0x200100000;

fn state() -> (StateExpressions, Expressions, Image) {
    let mut expressions = Expressions::default();
    let mut state = StateExpressions::new(State::new(BASE + 0x1000, STACK), &mut expressions, STACK - 0x10000, STACK + 0x10000);
    state.image_base = BASE;
    state.image_ranges = Arc::new(vec![(0, 0x400), (0x2000, 0x2000)]);
    (state, expressions, Image::default())
}

fn rip_load(target: u64) -> Instruction {
    let mut instruction = Instruction::default();
    instruction.set_code(Code::Mov_r64_rm64);
    instruction.set_ip(target - 0x100);
    instruction.set_len(7);
    instruction.set_op0_register(R::RAX);
    instruction.set_op1_kind(OpKind::Memory);
    instruction.set_memory_base(R::RIP);
    instruction.set_memory_displacement64(target);
    instruction.set_memory_displ_size(4);
    instruction
}

fn emit_value(mut registers: [Id; 16], flags: Id, arena: &mut Expressions, value: Id) -> Result<codegen::Program> {
    registers[0] = value;
    let target = arena.constant(BASE + 0x1000);
    let blocks =
        [Block { paths: vec![Path { conditions: Vec::new(), stores: Vec::new(), assignments: Vec::new(), end: End::Transfer { registers, flags, target } }] }];
    let function = Function { arena, blocks: &blocks, slots: 34, start: Start::Function(0x1000), guest_stack: 0 };
    codegen::emit(&[function], BASE, 0x6000, &Budget::new()?)
}

#[test]
fn absolute_host_reads_remain_loads_and_emit_image_relocations() -> Result<()> {
    let (state, mut expressions, mut image) = state();
    let address = BASE + 0x2010;
    image.add(address, vec![0x42; 8])?;
    let pointer = expressions.constant(address);
    let value = state.read(&mut expressions, &image, address, 8, pointer)?;
    let Expr::Load(pointer, 64, R::DS, 0) = *expressions.node(value) else { anyhow::bail!("host read did not remain a load") };
    assert!(expressions.relocatable(pointer));
    assert!(expressions.guest_pointer(pointer));
    let program = emit_value(state.registers, state.flags, &mut expressions, value)?;
    assert!(!program.relocations.is_empty());
    Ok(())
}

#[test]
fn rip_relative_loads_and_lea_preserve_host_identity_without_clobbering_scratch() -> Result<()> {
    let (mut state, mut expressions, image) = state();
    let scratch = state.stack_start - 0x10000;
    let saved = 0x1122334455667788;
    state.cpu.write(&image, scratch, 8, Value::constant(saved));
    let instruction = rip_load(BASE + 0x2010);
    assert!(state.step(&mut expressions, &image, &instruction)?.is_none());
    assert!(matches!(expressions.node(state.registers[0]), Expr::Load(_, 64, R::DS, 0)));
    assert_eq!(state.cpu.read(&image, scratch, 8).get(), Some(saved));
    assert_eq!(state.cpu.registers[0].get(), None);
    let mut lea = instruction;
    lea.set_code(Code::Lea_r64_m);
    assert!(state.step(&mut expressions, &image, &lea)?.is_none());
    assert!(expressions.relocatable(state.registers[0]));
    assert_eq!(state.cpu.registers[0].get(), Some(BASE + 0x2010));
    Ok(())
}

#[test]
fn real_external_memory_and_dynamic_cells_are_not_vm_private_inputs() -> Result<()> {
    let (state, mut expressions, image) = state();
    let address = 0x7fff12345000;
    let pointer = expressions.constant(address);
    let value = state.read(&mut expressions, &image, address, 4, pointer)?;
    assert!(matches!(expressions.node(value), Expr::Load(p, 32, R::DS, 0) if *p == pointer));
    let cell = expressions.intern(Expr::Cell(0));
    assert_eq!(state.guest_address(&mut expressions, cell, Some(BASE + 0x2010), 8)?, Some(cell));
    // A hole between the mapped header and section is not an image symbol.
    let hole = expressions.constant(BASE + 0x1000);
    assert_eq!(state.guest_address(&mut expressions, hole, Some(BASE + 0x1000), 8)?, Some(hole));
    Ok(())
}

#[test]
fn private_unknown_bytes_stay_rejected_and_mixed_ranges_do_not_escape() -> Result<()> {
    let (state, mut expressions, image) = state();
    let start = 0x300000000;
    expressions.private_range(start, 0x100);
    let pointer = expressions.constant(start + 8);
    let value = state.read(&mut expressions, &image, start + 8, 8, pointer)?;
    assert!(emit_value(state.registers, state.flags, &mut expressions, value).is_err());
    let mixed = expressions.constant(start + 0xfc);
    assert!(state.guest_address(&mut expressions, mixed, Some(start + 0xfc), 8).is_err());
    Ok(())
}

#[test]
fn guest_writes_invalidate_aliases_and_keep_segments_and_epochs_distinct() -> Result<()> {
    let (mut state, mut expressions, _) = state();
    let address = BASE + 0x2010;
    let raw = expressions.constant(address);
    let pointer = state.guest_address(&mut expressions, raw, Some(address), 8)?.context("missing guest pointer")?;
    let old_load = state.guest_read(&mut expressions, pointer, 8, R::DS).0;
    state.guest_values.insert((address, 8), Value::constant(0x55));
    let value = expressions.constant(0x1234);
    state.guest_write(&mut expressions, pointer, 8, value, Value::constant(0x1234), R::SS);
    assert!(state.guest_values.is_empty());
    assert_eq!(state.guest_read(&mut expressions, pointer, 8, R::DS).0, value);
    assert_eq!(state.guest_read(&mut expressions, pointer, 8, R::FS).1.get(), None);
    let one = expressions.constant(1);
    let alias = expressions.binary(M::Add, pointer, one, 64);
    state.guest_write(&mut expressions, alias, 1, one, Value::constant(1), R::DS);
    let load = state.guest_read(&mut expressions, pointer, 8, R::DS).0;
    assert_ne!(load, old_load);
    assert!(matches!(expressions.node(load), Expr::Load(_, 64, R::DS, 2)));
    let image_base = expressions.intern(Expr::ImageBase);
    state.image_signature = 0x5a4d;
    let segmented = state.guest_read(&mut expressions, image_base, 2, R::GS).0;
    assert!(matches!(expressions.node(segmented), Expr::Load(_, 16, R::GS, 2)));
    Ok(())
}

#[test]
fn retired_stack_bytes_remain_errors() {
    let (mut state, mut expressions, image) = state();
    state.retired_stack = state.stack_start + 8;
    let pointer = expressions.constant(state.stack_start);
    assert!(state.read(&mut expressions, &image, state.stack_start, 8, pointer).is_err());
}

#[test]
fn host_sections_bound_normalization_and_keep_private_arenas_outside_the_image() -> Result<()> {
    let host_size = 0x1000000;
    let profile = Arc::new(Profile {
        base: BASE,
        runtime_rva: 0,
        streams: vec![(0x2000, 0, 2)],
        handlers: Default::default(),
        patch: [0; 12],
        dispatcher: vec![0; 16],
        decoder: 0,
    });
    let mut session = Session::from_start(b"MZ", profile, Start::Function(0x2000), 0x2000, Budget::new()?, host_size)?;
    assert!(session.loader_base >= BASE + host_size);
    let mut header = vec![0; 0x200];
    header[..2].copy_from_slice(b"MZ");
    put_u32_at(&mut header, 0x3c, 0x80)?;
    header[0x80..0x84].copy_from_slice(b"PE\0\0");
    header[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
    header[0x94..0x96].copy_from_slice(&0xf0u16.to_le_bytes());
    header[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
    put_u64_at(&mut header, 0x98 + 24, BASE)?;
    put_u32_at(&mut header, 0x98 + 56, host_size as u32)?;
    put_u32_at(&mut header, 0x98 + 60, 0x200)?;
    put_u32_at(&mut header, 0x188 + 8, 0x100)?;
    put_u32_at(&mut header, 0x188 + 12, 0x2000)?;
    put_u32_at(&mut header, 0x188 + 16, 0x300)?;
    session.fixed_host_header(&header)?;
    assert_eq!(&*session.initial.image_ranges, &[(0, 0x200), (0x2000, 0x300)]);
    Ok(())
}
