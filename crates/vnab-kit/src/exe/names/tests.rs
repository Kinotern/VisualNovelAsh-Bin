//! 手工拼的小 PE（[`crate::exe::fake`]）。

use super::*;
use crate::exe::fake::{self, Arg, Call};

fn found(bytes: Vec<u8>, opts: &Options) -> Vec<Found> {
    let img = Image::parse(bytes).unwrap();
    analyze(&img, opts).unwrap().found
}

#[test]
fn literals_passed_to_create_file() {
    let exe = fake::exe(&[Call::open("data\\a.txt", false, 3), Call::open("b.tjs", true, 3), Call::open("save.dat", false, 2)], &[]);
    let f = found(exe.clone(), &Options::default());
    let names: Vec<&str> = f.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["data\\a.txt", "b.tjs"], "新建写的 save.dat 不算");
    assert!(f.iter().all(|x| x.complete && x.tail.is_none()));
    assert_eq!(f[0].reader, "KERNEL32.dll!CreateFileA");
    assert_eq!(f[1].strings[0].2, "UTF-16LE");
    // 偏移指向文件里的字符串。
    let (off, _, _) = f[0].strings[0];
    assert_eq!(&exe[off..off + 10], b"data\\a.txt");
    assert!(f[0].detail(std::path::Path::new("x.exe"), 0).contains("x.exe"));
}

#[test]
fn names_through_a_wrapper() {
    let f = found(fake::exe_wrapped(&["one.ybn", "two.ybn"], &[]), &Options::default());
    let names: Vec<&str> = f.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["one.ybn", "two.ybn"]);
    assert_eq!(f[0].chain.len(), 2, "调用处 → 包装函数里的调用处");
}

#[test]
fn engine_readers() {
    // 引擎自己的读取函数：给了就按它认（这里拿包装函数当读取函数）。
    let img = Image::parse(fake::exe_wrapped(&["x.dat"], &[])).unwrap();
    let wrapper = img.starts().iter().copied().max().unwrap();
    let opts = Options { readers: vec![Reader { func: wrapper, input: Loc::stack(0), w: 1, label: "reader".into() }], ..Options::default() };
    let f = analyze(&img, &opts).unwrap().found;
    assert!(f.iter().any(|x| x.name == "x.dat" && x.reader == "reader"), "{f:?}");
}

#[test]
fn formatted_names_are_partial() {
    // wsprintfA(缓冲, "save\\%03d.sav", 1) 再 CreateFileA(缓冲)：缓冲在栈外的全局里，格式化的结果是部分名字。
    let exe = fake::exe(
        &[
            Call { dll: "USER32.dll", func: "wsprintfA", args: vec![Arg::K(0x40_3000), Arg::Str("save\\%03d.sav", false), Arg::K(1)] },
            Call {
                dll: "KERNEL32.dll",
                func: "CreateFileA",
                args: vec![Arg::K(0x40_3000), Arg::K(0x8000_0000), Arg::K(1), Arg::K(0), Arg::K(3), Arg::K(0x80), Arg::K(0)],
            },
        ],
        &[],
    );
    let f = found(exe, &Options::default());
    assert!(f.iter().all(|x| !x.complete), "{f:?}");
}

#[test]
fn packed_programs_are_reported() {
    let img = Image::parse(fake::packed()).unwrap();
    assert!(packed(&img).is_some());
    assert!(packed_file(&fake::packed()).is_some());
    assert!(packed_file(&fake::exe(&[Call::open("a", false, 3)], &[])).is_none());
    assert!(packed_file(b"MZ").is_none());
}

#[test]
fn rendering_rules() {
    assert_eq!(collapse_separators("a\\\\b//c"), "a\\b/c");
    assert!(is_device("CONOUT$") && is_device("nul") && is_device("COM1.txt") && !is_device("config.txt"));
    assert!(!informative(&[None, Some(".wav".into())]) && informative(&[None, Some("\\yscfg.dat".into())]));
    assert!(!informative(&[None, Some("\\".into())]));
}

#[test]
fn wide_strings_read_wrong_are_rejected() {
    // 单字节的 "krmovie.dll" 当 UTF-16 读是一串汉字：不算。
    let img = Image::parse(fake::exe(&[Call::open("krmovie.dll", false, 3)], &[])).unwrap();
    let (cx, _) = context(&img, &Options::default());
    let at = 0x40_0000 + 0x2000 + 4;
    assert_eq!(cx.text(at, 1).as_deref(), Some("krmovie.dll"));
    assert_eq!(cx.text(at, 2), None);
}

#[test]
fn nothing_after_a_call_that_does_not_return() {
    // 不返回的函数（调完 RaiseException 紧跟 int3）之后的代码走不到：那里的名字不算；返回的照算。
    assert!(found(fake::exe_after_call("after.txt", true), &Options::default()).is_empty());
    let f = found(fake::exe_after_call("after.txt", false), &Options::default());
    assert!(f.iter().any(|x| x.name == "after.txt"), "{f:?}");
}

#[test]
fn written_globals_near_u32_max_does_not_overflow() {
    let mut img = Image::parse(fake::exe(&[Call::open("a.txt", false, 3)], &[])).unwrap();
    // `mov dword ptr [0xFFFFFFFC], eax`（A3 FC FF FF FF）曾因 `x += 4` 溢出回绕到 0 导致 OOM。
    let ins = iced_x86::Decoder::with_ip(32, &[0xA3, 0xFC, 0xFF, 0xFF, 0xFF], 0x40_1000, iced_x86::DecoderOptions::NONE).decode();
    img.ins.push(ins);
    let globals = written_globals(&img);
    assert!(globals.contains(&0xFFFF_FFFC));
    assert!(globals.len() < 16, "{globals:?}");
    // 验证 `Image::va_of` 正确复用 `Image::sections` 映射。
    let off = img.offset(0x40_2004).unwrap();
    assert_eq!(img.va_of(off), Some(0x40_2004));
}
