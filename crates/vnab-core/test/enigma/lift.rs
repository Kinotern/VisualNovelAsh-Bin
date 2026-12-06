use super::super::{
    budget::Budget,
    codegen::{self, Function},
    graph::{Block, End, Path, Start},
};
use super::*;
use iced_x86::{Decoder, DecoderOptions, code_asm::*};

const BASE: u32 = 0x400000;
const GLOBAL: u32 = BASE + 0x2010;
const STACK: u32 = 0x20010000;

fn fixture() -> (StateExpressions, Expressions, Image) {
    let mut expressions = Expressions::default();
    let cpu = State::new(0x1000, STACK);
    let mut state = StateExpressions::new(cpu, &mut expressions, STACK - 0x1000, STACK + 0x1000);
    state.image_base = BASE;
    state.image_ranges = Arc::new(vec![(0, 0x400), (0x1000, 0x3000)]);
    (state, expressions, Image::default())
}

fn execute(state: &mut StateExpressions, expressions: &mut Expressions, image: &Image, assemble: impl FnOnce(&mut CodeAssembler) -> Result<()>) -> Result<()> {
    let mut assembler = CodeAssembler::new(32)?;
    assemble(&mut assembler)?;
    let bytes = assembler.assemble(0x1000)?;
    for instruction in Decoder::with_ip(32, &bytes, 0x1000, DecoderOptions::NONE) {
        anyhow::ensure!(!instruction.is_invalid(), "invalid synthetic instruction");
        anyhow::ensure!(state.step(expressions, image, &instruction)?.is_none(), "unexpected branch in synthetic block");
    }
    Ok(())
}

fn image_rva(expressions: &Expressions, pointer: Id) -> Option<u32> {
    match *expressions.node(pointer) {
        Expr::ImageBase => Some(0),
        Expr::Binary(M::Add, base, offset, 32) if matches!(expressions.node(base), Expr::ImageBase) => expressions.value(offset),
        _ => None,
    }
}

fn emit_value(mut registers: [Id; 8], flags: Id, arena: &mut Expressions, value: Id) -> Result<codegen::Program> {
    registers[0] = value;
    let target = arena.constant(BASE + 0x1000);
    let blocks =
        [Block { paths: vec![Path { conditions: Vec::new(), stores: Vec::new(), assignments: Vec::new(), end: End::Transfer { registers, flags, target } }] }];
    let function = Function { arena, blocks: &blocks, slots: 18, start: Start::Function(0x1000), guest_stack: 0 };
    codegen::emit(&[function], BASE, 0x6000, &Budget::new()?)
}

#[test]
fn absolute_host_load_is_live_and_relocatable() -> Result<()> {
    let (mut state, mut expressions, mut image) = fixture();
    // Even a mapped initial value must not specialize a mutable host global.
    image.add(GLOBAL, 0x12345678u32.to_le_bytes().to_vec())?;
    execute(&mut state, &mut expressions, &image, |asm| {
        asm.mov(eax, dword_ptr(GLOBAL))?;
        Ok(())
    })?;
    let Expr::Load(pointer, width, segment, epoch) = *expressions.node(state.registers[0]) else {
        bail!("host load was replaced by an input or a constant");
    };
    assert_eq!((image_rva(&expressions, pointer), width, segment, epoch), (Some(GLOBAL - BASE), 32, R::DS, 0));
    assert!(state.cpu.registers[0].get().is_none());
    assert!(!state.words.contains_key(&GLOBAL));
    assert!(state.stores.is_empty());
    let program = emit_value(state.registers, state.flags, &mut expressions, state.registers[0])?;
    assert!(!program.relocations.is_empty(), "absolute host load must emit a HIGHLOW relocation");
    Ok(())
}

#[test]
fn absolute_store_forwards_until_an_unknown_alias_write() -> Result<()> {
    let (mut state, mut expressions, image) = fixture();
    execute(&mut state, &mut expressions, &image, |asm| {
        asm.mov(dword_ptr(GLOBAL), 7i32)?;
        asm.mov(eax, dword_ptr(GLOBAL))?;
        Ok(())
    })?;
    assert_eq!(state.stores.len(), 1);
    assert_eq!(image_rva(&expressions, state.stores[0].address), Some(GLOBAL - BASE));
    assert_eq!(state.stores[0].epoch, 0);
    assert_eq!(expressions.value(state.registers[0]), Some(7));
    assert_eq!(state.cpu.registers[0].get(), Some(7));
    assert!(!state.words.contains_key(&GLOBAL));
    execute(&mut state, &mut expressions, &image, |asm| {
        asm.mov(dword_ptr(ecx), 9i32)?;
        asm.mov(ebx, dword_ptr(GLOBAL))?;
        Ok(())
    })?;
    let Expr::Load(pointer, 32, R::DS, epoch) = *expressions.node(state.registers[3]) else {
        bail!("aliased host read reused a stale value");
    };
    assert_eq!(image_rva(&expressions, pointer), Some(GLOBAL - BASE));
    assert_eq!(epoch, 2);
    assert!(state.cpu.registers[3].get().is_none());
    Ok(())
}

#[test]
fn lea_rebases_only_proven_image_addresses() -> Result<()> {
    let (mut state, mut expressions, image) = fixture();
    execute(&mut state, &mut expressions, &image, |asm| {
        asm.lea(eax, dword_ptr(GLOBAL))?;
        asm.lea(ebx, dword_ptr(0x70001000u32))?;
        Ok(())
    })?;
    assert_eq!(image_rva(&expressions, state.registers[0]), Some(GLOBAL - BASE));
    assert_eq!(expressions.value(state.registers[3]), Some(0x70001000));
    let dynamic = expressions.intern(Expr::Cell(30));
    assert_eq!(state.guest_address(&mut expressions, dynamic, Some(GLOBAL), 4)?, Some(dynamic));
    Ok(())
}

#[test]
fn flat_segments_alias_but_fs_and_gs_do_not() {
    let (mut state, mut expressions, _) = fixture();
    let pointer = expressions.intern(Expr::ImageBase);
    let value = expressions.constant(7);
    state.image_signature = 0x5a4d;
    state.guest_write(&mut expressions, pointer, 2, value, Value::constant(7), R::DS);
    assert_eq!(state.guest_read(&mut expressions, pointer, 2, R::SS).0, value);
    for segment in [R::FS, R::GS] {
        let (loaded, numeric) = state.guest_read(&mut expressions, pointer, 2, segment);
        assert!(matches!(expressions.node(loaded), Expr::Load(address, 16, actual_segment, 1) if *address == pointer && *actual_segment == segment));
        assert!(numeric.get().is_none());
    }
}

#[test]
fn private_unknown_and_retired_stack_are_not_host_loads() -> Result<()> {
    let (mut state, mut expressions, image) = fixture();
    let address = STACK - 0x80;
    let pointer = expressions.intern(Expr::PrivateAddress(address));
    let read = state.read(&mut expressions, &image, address, 1, pointer)?;
    assert!(!matches!(expressions.node(read), Expr::Load(..)));
    assert!(emit_value(state.registers, state.flags, &mut expressions, read).is_err());
    assert!((0..expressions.len() as u32).any(|id| matches!(expressions.node(id), Expr::Input(input) if *input == 0x80000000 | address)));
    state.retired_stack = address + 1;
    assert!(state.read(&mut expressions, &image, address, 1, pointer).is_err());
    let value = expressions.constant(7);
    state.write(&mut expressions, address, 1, value);
    let rewritten = state.read(&mut expressions, &image, address, 1, pointer)?;
    assert_eq!(expressions.value(rewritten), Some(7));
    Ok(())
}

#[test]
fn guest_operand_preserves_numeric_private_scratch() -> Result<()> {
    let (mut state, mut expressions, image) = fixture();
    let temporary = state.stack_start.wrapping_sub(0x10000) & !3;
    state.cpu.write(&image, temporary, 4, Value::constant(0x5a1234a5));
    execute(&mut state, &mut expressions, &image, |asm| {
        asm.mov(al, byte_ptr(GLOBAL))?;
        Ok(())
    })?;
    assert_eq!(state.cpu.read(&image, temporary, 4).get(), Some(0x5a1234a5));
    Ok(())
}
