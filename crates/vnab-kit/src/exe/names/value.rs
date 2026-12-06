//! 执行器用的值、访问路径、名字。

/// 函数入口处的一个输入：寄存器（eax ecx edx ebx esp ebp esi edi 的序号），或入口 esp 之上的栈位置
/// （`Arg(4)` 是第一个栈参数，`[esp+4]`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Loc {
    Reg(u8),
    Arg(i32),
}

impl Loc {
    pub const EAX: Loc = Loc::Reg(0);
    pub const ECX: Loc = Loc::Reg(1);
    pub const EDX: Loc = Loc::Reg(2);

    /// 第 `n` 个（从 0 数）栈参数。
    #[must_use]
    pub fn stack(n: i32) -> Loc {
        Loc::Arg(4 + 4 * n)
    }

    #[must_use]
    pub fn label(self) -> String {
        const R: [&str; 8] = ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
        match self {
            Loc::Reg(r) => R.get(usize::from(r)).copied().unwrap_or("?").to_owned(),
            Loc::Arg(k) => format!("[esp+{k:X}h]"),
        }
    }
}

/// 访问路径的起点：函数的一个输入，或一个固定地址（全局变量、字符串常量）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Root {
    In(Loc),
    Glob(u32),
}

/// 一个值：从起点出发，每一步 `取 [当前 + 步]` 的 4 字节，最后加 `off`。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Path {
    pub root: Root,
    pub steps: Vec<i32>,
    pub off: i32,
}

impl Path {
    #[must_use]
    pub fn input(l: Loc) -> Path {
        Path { root: Root::In(l), steps: Vec::new(), off: 0 }
    }

    #[must_use]
    pub fn glob(a: u32) -> Path {
        Path { root: Root::Glob(a), steps: Vec::new(), off: 0 }
    }

    /// 加偏移。
    #[must_use]
    pub fn plus(&self, k: i32) -> Path {
        Path { root: self.root.clone(), steps: self.steps.clone(), off: self.off.wrapping_add(k) }
    }

    /// 取 `[这个值 + k]`。
    #[must_use]
    pub fn load(&self, k: i32) -> Path {
        let mut steps = self.steps.clone();
        steps.push(self.off.wrapping_add(k));
        Path { root: self.root.clone(), steps, off: 0 }
    }

    #[must_use]
    pub fn is_input(&self) -> bool {
        matches!(self.root, Root::In(_))
    }

    #[must_use]
    pub fn label(&self) -> String {
        let mut s = match &self.root {
            Root::In(l) => l.label(),
            Root::Glob(a) => format!("0x{a:X}"),
        };
        for st in &self.steps {
            s = if *st == 0 { format!("[{s}]") } else { format!("[{s}{st:+#X}]") };
        }
        if self.off != 0 {
            s = format!("{s}{:+#X}", self.off);
        }
        s
    }
}

/// 名字里算不出的一段。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Hole {
    /// 运行时才写进去的全局缓冲（地址）。
    Global(u32),
    /// `GetModuleFileName` 取的程序路径。
    Module,
    /// `GetCurrentDirectory` 取的当前目录。
    CurDir,
    /// 格式串里的一个转换（如 `%05d`）。
    Format(String),
    /// 和名字一起传给构造它的函数、值算不出的参数。
    Arg,
    /// 待查的输入（找读取函数用）；数字是经过几层构造。
    Marker(u8),
    /// 别的算不出的东西。
    Unknown,
}

/// 名字的一段。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Part {
    /// 文件里 `va` 起的字符串常量（宽度在读取函数处才定）。
    Mem(u32),
    /// 已经解出的文字（格式串的固定部分）。
    Text(String),
    /// 这个路径的值所指的名字（在调用者那里才算得出）。
    Of(Path),
    Hole(Hole),
}

/// 一个名字：几段接起来；`loose` 是各段的先后算不出（由一个函数把几样东西拼起来，拼法不知道）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Name {
    pub parts: Vec<Part>,
    pub loose: bool,
    /// 推断出的构造：把名字装进对象的函数（地址）。
    pub built: Vec<u32>,
}

impl Name {
    #[must_use]
    pub fn one(p: Part) -> Name {
        Name { parts: vec![p], loose: false, built: Vec::new() }
    }

    /// 后面接上另一个名字。
    #[must_use]
    pub fn then(mut self, o: &Name) -> Name {
        self.parts.extend(o.parts.iter().cloned());
        self.loose |= o.loose;
        for f in &o.built {
            if !self.built.contains(f) {
                self.built.push(*f);
            }
        }
        self
    }

    pub fn has_input(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Of(x) if x.is_input()))
    }

    /// 带着待查输入的层数（没有是 None）。
    pub fn marker(&self) -> Option<u8> {
        self.parts.iter().find_map(|p| match p {
            Part::Hole(Hole::Marker(n)) => Some(*n),
            _ => None,
        })
    }

    /// 有用的内容：至少一段不是“算不出”。
    pub fn useful(&self) -> bool {
        self.parts.iter().any(|p| !matches!(p, Part::Hole(Hole::Unknown | Hole::Arg)))
    }
}
