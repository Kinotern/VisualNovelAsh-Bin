//! 单元测试：手工拼一个最小的 32 位 PE（代码节 + 数据节 + RTTI），覆盖三种下标写法、上限、各种报错。

use super::ExeData;
use super::image::Image;
use super::kinds;
use super::table;

const BASE: u32 = 0x40_0000;
const CODE_RVA: u32 = 0x1000;
const DATA_RVA: u32 = 0x2000;
const CODE: usize = 0x400;
const DATA: usize = 0x1000;

/// 拼 PE 用：代码、数据分开往后写，返回虚拟地址。
struct Pe {
    code: Vec<u8>,
    data: Vec<u8>,
}

impl Pe {
    fn new() -> Self {
        Pe { code: Vec::new(), data: vec![0; 0x10] }
    }
    fn code_va(&self) -> u32 {
        BASE + CODE_RVA + self.code.len() as u32
    }
    fn data_va(&self) -> u32 {
        BASE + DATA_RVA + self.data.len() as u32
    }
    fn put(&mut self, b: &[u8]) -> u32 {
        while !self.data.len().is_multiple_of(4) {
            self.data.push(0);
        }
        let va = self.data_va();
        self.data.extend_from_slice(b);
        va
    }
    fn string(&mut self, s: &str) -> u32 {
        let (b, _, _) = encoding_rs::SHIFT_JIS.encode(s);
        let mut v = b.to_vec();
        v.push(0);
        self.put(&v)
    }
    /// 类的 RTTI（类型描述、COL）和只有一项（`slot`）的虚表；返回虚表地址。
    fn class(&mut self, name: &str, slot: u32) -> u32 {
        let mut td = vec![0u8; 8];
        td.extend_from_slice(format!(".?AV{name}@@\0").as_bytes());
        let td = self.put(&td);
        let mut col = vec![0u8; 12];
        col.extend_from_slice(&td.to_le_bytes());
        col.extend_from_slice(&[0; 4]);
        let col = self.put(&col);
        let mut vt = col.to_le_bytes().to_vec();
        vt.extend_from_slice(&slot.to_le_bytes());
        self.put(&vt) + 4
    }
    fn emit(&mut self, b: &[u8]) {
        self.code.extend_from_slice(b);
    }
    fn call(&mut self, target: u32) {
        let next = self.code_va() + 5;
        self.emit(&[0xE8]);
        self.emit(&(target.wrapping_sub(next)).to_le_bytes());
    }
    fn build(&self) -> Vec<u8> {
        let mut b = vec![0u8; DATA + 0x1000];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C] = 0x80;
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&0x14Cu16.to_le_bytes());
        b[0x86] = 2;
        b[0x94] = 0xE0;
        b[0x80 + 24 + 28..0x80 + 24 + 32].copy_from_slice(&BASE.to_le_bytes());
        let table = 0x80 + 24 + 0xE0;
        for (i, (va, raw, size, flags)) in
            [(CODE_RVA, CODE as u32, (DATA - CODE) as u32, 0x2000_0000u32), (DATA_RVA, DATA as u32, 0x1000, 0)].into_iter().enumerate()
        {
            let s = table + i * 40;
            for (o, v) in [(8, size), (12, va), (16, size), (20, raw), (36, flags)] {
                b[s + o..s + o + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        b[CODE..CODE + self.code.len()].copy_from_slice(&self.code);
        b[DATA..DATA + self.data.len()].copy_from_slice(&self.data);
        b
    }
}

fn button_table(pe: &mut Pe, n: usize, prefix: &str) -> u32 {
    let mut rows = Vec::new();
    for i in 0..n {
        let t = pe.string(&format!("{prefix}{i}ターゲット.vrm"));
        let c = pe.string(&format!("{prefix}{i}クリック.vrm"));
        let mut r = Vec::new();
        for p in [0, t, c, 0, 0, 0, 0] {
            r.extend_from_slice(&p.to_le_bytes());
        }
        r.extend_from_slice(&(i as i32 * 10).to_le_bytes());
        r.extend_from_slice(&(-1i32).to_le_bytes());
        r.extend_from_slice(&(i as i32).to_le_bytes());
        rows.push(r);
    }
    pe.put(&rows.concat())
}

/// 选项：哪些类在、标题 / 音乐用哪种代码写法。
#[derive(Clone, Copy)]
struct Opts {
    generation: bool,
    gui_title: bool,
    /// 标题：调试版写法（`[ebp-14h]` 循环）还是发布版（`edi` 循环）
    release_title: bool,
    /// 音乐表有没有上限
    music_bound: bool,
    /// 文本窗表再引用一次另一张 64 字节的表（定不下来）
    second_text_table: bool,
}

const OK: Opts = Opts { generation: true, gui_title: false, release_title: false, music_bound: true, second_text_table: false };

fn exe(o: Opts) -> Vec<u8> {
    let mut pe = Pe::new();
    // 代码：0 处是入口（调用后面的每个函数），先空出位置。
    let stub = BASE + CODE_RVA + 0x10;
    pe.emit(&[0x90; 0x10]);
    pe.emit(&[0x31, 0xC0, 0xC3]); // stub: xor eax,eax; ret
    pe.emit(&[0xCC; 0x0D]);

    let mess = pe.string("mess_win_type");
    let mut tw = Vec::new();
    for r in 0..2i32 {
        for v in [24, 700, 0, 12, 214, 475 + r, 26, 700, 0, 0, 111, 477, 1, 1, 1, 10] {
            tw.extend_from_slice(&v.to_le_bytes());
        }
    }
    let text = pe.put(&tw);
    let other = pe.put(&[0u8; 128]);
    let title = button_table(&mut pe, 6, "タイトル");
    let music = button_table(&mut pe, 3, "音楽");
    let vt_title = pe.class("CTitleBtn@TitleScene", stub);
    let vt_sound = pe.class("CSoundBtn@ModeSoundScene", stub);
    if o.generation {
        pe.class(kinds::GENERATION_CLASS, stub);
    }
    if o.gui_title {
        pe.class("TitleDialog@GuiTitleDialog@GuiControl", stub);
    }
    let mut funcs = Vec::new();

    // 文本窗：push "mess_win_type"; call; cmp eax,2; jae; shl eax,6; add eax,表; ret
    funcs.push(pe.code_va());
    pe.emit(&[0x55, 0x8B, 0xEC, 0x68]);
    pe.emit(&mess.to_le_bytes());
    pe.call(stub);
    pe.emit(&[0x83, 0xF8, 0x02, 0x73, 0x08, 0xC1, 0xE0, 0x06, 0x05]);
    pe.emit(&text.to_le_bytes());
    pe.emit(&[0x5D, 0xC3]);
    if o.second_text_table {
        // 同一函数里：mov ecx,[ebp-8]; cmp ecx,2; jae; shl ecx,6; add ecx,另一张表
        pe.code.truncate(pe.code.len() - 2);
        pe.emit(&[0x8B, 0x4D, 0xF8, 0x83, 0xF9, 0x02, 0x73, 0x09, 0xC1, 0xE1, 0x06, 0x81, 0xC1]);
        pe.emit(&other.to_le_bytes());
        pe.emit(&[0x5D, 0xC3]);
    }
    pe.emit(&[0xCC; 4]);

    // 标题按钮的构造：mov dword ptr [eax], 虚表；循环 6 次取 表 + i*28h
    funcs.push(pe.code_va());
    pe.emit(&[0x55, 0x8B, 0xEC, 0xC7, 0x00]);
    pe.emit(&vt_title.to_le_bytes());
    if o.release_title {
        // xor edi,edi; cmp edi,6; jae; lea edx,[edi+edi*4]; lea eax,[edx*8+表]; push eax; inc edi; jmp
        pe.emit(&[0x31, 0xFF, 0x83, 0xFF, 0x06, 0x73, 0x0E, 0x8D, 0x14, 0xBF, 0x8D, 0x04, 0xD5]);
        pe.emit(&title.to_le_bytes());
        pe.emit(&[0x50, 0x47, 0xEB, 0xED]);
    } else {
        // mov [ebp-14h],0; cmp [ebp-14h],6; jae; mov edx,[ebp-14h]; imul edx,edx,28h; add edx,表; push edx
        pe.emit(&[0xC7, 0x45, 0xEC, 0, 0, 0, 0, 0x83, 0x7D, 0xEC, 0x06, 0x73, 0x0C, 0x8B, 0x55, 0xEC, 0x6B, 0xD2, 0x28, 0x81, 0xC2]);
        pe.emit(&title.to_le_bytes());
        pe.emit(&[0x52]);
    }
    pe.emit(&[0x5D, 0xC3, 0xCC, 0xCC]);

    // 音乐鉴赏按钮的构造
    funcs.push(pe.code_va());
    pe.emit(&[0x55, 0x8B, 0xEC, 0xC7, 0x00]);
    pe.emit(&vt_sound.to_le_bytes());
    if o.music_bound {
        pe.emit(&[0x83, 0x7D, 0xEC, 0x03, 0x73, 0x0C]);
    }
    pe.emit(&[0x8B, 0x55, 0xEC, 0x6B, 0xD2, 0x28, 0x81, 0xC2]);
    pe.emit(&music.to_le_bytes());
    pe.emit(&[0x52, 0x5D, 0xC3, 0xCC]);

    // 入口：调用每个函数，函数起点由此而来。
    let mut entry = Pe { code: Vec::new(), data: Vec::new() };
    for f in funcs {
        let next = BASE + CODE_RVA + entry.code.len() as u32 + 5;
        entry.emit(&[0xE8]);
        entry.emit(&(f.wrapping_sub(next)).to_le_bytes());
    }
    entry.emit(&[0xC3]);
    assert!(entry.code.len() <= 0x10);
    pe.code[..entry.code.len()].copy_from_slice(&entry.code);
    pe.build()
}

/// 三种表都找得到：项数、内容、位置。
#[test]
fn reads_all_tables() {
    for release in [false, true] {
        // 合成的 PE 里没有变量名表，ExeData 整个读会报错；这里直接读表。
        assert!(ExeData::from_exe("Start.exe", exe(Opts { release_title: release, ..OK })).is_err());
        let img = Image::parse(exe(Opts { release_title: release, ..OK })).unwrap();
        let t = kinds::read(&img).unwrap();
        assert_eq!(t.text_window.len(), 2);
        assert_eq!(t.text_window[1].body, [214, 476]);
        assert_eq!(t.text_window[0].body_font, [24, 700, 0, 12]);
        assert_eq!(t.title_button.len(), 6, "release {release}");
        assert_eq!(t.title_button[5].images[1], "タイトル5ターゲット.vrm");
        assert_eq!(t.title_button[5].images[0], "");
        assert_eq!((t.title_button[5].pos, t.title_button[5].timeline), ([50, -1], 5));
        assert_eq!(t.music_button.len(), 3);
        assert!(t.absent.is_empty());
        assert_eq!(t.found.iter().map(|f| (f.kind, f.count)).collect::<Vec<_>>(), [("text_window", 2), ("title_button", 6), ("music_button", 3)]);
    }
}

/// 有 GuiTitleDialog 的程序：标题按钮表记为“没有”，不去找。
#[test]
fn gui_title_is_absent() {
    let img = Image::parse(exe(Opts { gui_title: true, ..OK })).unwrap();
    let t = kinds::read(&img).unwrap();
    assert!(t.title_button.is_empty());
    assert_eq!(t.absent.iter().map(|a| a.kind).collect::<Vec<_>>(), ["title_button"]);
}

/// 报错：下标没有上限、一个函数里两张候选表、不是 PE。
#[test]
fn errors() {
    // 别的一代（HTP）：不报错，文本窗表写进 absent；标题 / 音乐鉴赏的按钮表照样读（HTP 也有 CTitleBtn / CSoundBtn）
    let t = kinds::read(&Image::parse(exe(Opts { generation: false, ..OK })).unwrap()).unwrap();
    assert_eq!(t.absent.iter().map(|a| a.kind).collect::<Vec<_>>(), ["text_window"]);
    assert_eq!((t.title_button.len(), t.music_button.len()), (6, 3));
    let e = kinds::read(&Image::parse(exe(Opts { music_bound: false, ..OK })).unwrap()).unwrap_err().to_string();
    assert!(e.contains("music_button"), "{e}");
    let e = kinds::read(&Image::parse(exe(Opts { second_text_table: true, ..OK })).unwrap()).unwrap_err().to_string();
    assert!(e.contains("text_window"), "{e}");
    assert!(Image::parse(b"MZ".to_vec()).is_err());
}

/// 下标式：三种写法的步长和上限；不是下标访问的引用不算。
#[test]
fn indexed_forms() {
    let img = Image::parse(exe(OK)).unwrap();
    let targets = table::branch_targets(&img);
    let mut seen = Vec::new();
    for k in 0..img.ins.len() {
        for v in super::image::operands(&img.ins[k]) {
            if img.is_data(v) {
                let f = img.function(img.ins[k].ip32()).unwrap();
                if let Some(ix) = table::resolve(&img, &targets, &f, k, v) {
                    seen.push(ix.dims.clone());
                }
            }
        }
    }
    assert_eq!(seen, [vec![(64, Some(2))], vec![(40, Some(6))], vec![(40, Some(3))]]);
}

/// 游戏目录：没有主程序报错；别的一代也照读（这个手工拼的程序没有变量名表，读不出就报错）。
#[test]
fn game_folder() {
    let dir = std::env::temp_dir().join(format!("vnab-params-exe-tables-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(ExeData::from_game(&dir).is_err());
    assert!(ExeData::for_port(&dir).unwrap().is_none());
    let mut b = exe(Opts { generation: false, ..OK });
    b.extend(b"[SCR-PARAMS]\0[SCR-MESSAGE]\0");
    std::fs::write(dir.join("Start.exe"), &b).unwrap();
    assert!(ExeData::for_port(&dir).is_err());
    assert!(ExeData::from_game(&dir).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 按路径执行：循环按代码自己的计数展开，参数从表里读出具体值；调用 `ret 4` 的函数后栈平衡。
#[test]
fn exec_unrolls_loop() {
    let mut pe = Pe::new();
    let table = pe.put(&[10u32, 20, 30].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
    // 入口：call G; ret
    let entry_call = pe.code_va();
    pe.emit(&[0xE8, 0, 0, 0, 0, 0xC3]);
    pe.emit(&[0xCC; 10]);
    // F: ret 4
    let f = pe.code_va();
    pe.emit(&[0xC2, 0x04, 0x00]);
    pe.emit(&[0xCC; 13]);
    // G
    let g = pe.code_va();
    pe.emit(&[0x55, 0x8B, 0xEC, 0x83, 0xEC, 0x08]); // push ebp; mov ebp,esp; sub esp,8
    pe.emit(&[0xC7, 0x45, 0xFC, 0, 0, 0, 0]); // mov dword [ebp-4],0
    let l = pe.code_va();
    pe.emit(&[0x8B, 0x45, 0xFC]); // mov eax,[ebp-4]
    pe.emit(&[0xFF, 0x34, 0x85]); // push dword [eax*4+table]
    pe.emit(&table.to_le_bytes());
    pe.call(f);
    pe.emit(&[0xFF, 0x45, 0xFC]); // inc dword [ebp-4]
    pe.emit(&[0x83, 0x7D, 0xFC, 0x03]); // cmp dword [ebp-4],3
    let next = pe.code_va() + 2;
    pe.emit(&[0x7C, l.wrapping_sub(next) as u8]); // jl L
    pe.emit(&[0x8B, 0xE5, 0x5D, 0xC3]); // mov esp,ebp; pop ebp; ret
    let rel = g.wrapping_sub(entry_call + 5).to_le_bytes();
    pe.code[1..5].copy_from_slice(&rel);
    let img = Image::parse(pe.build()).unwrap();
    let exec = super::exec::Exec::new(&img);
    let run = exec.run(g, &[(f, 1)].into()).unwrap();
    let args: Vec<_> = run.calls.iter().map(|c| c.args[0]).collect();
    use super::exec::V::K;
    assert_eq!(args, [K(10), K(20), K(30)]);
    assert_eq!(exec.arg_count(f), Some(1));
}
