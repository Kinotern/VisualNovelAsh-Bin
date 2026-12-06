//! Cxdec 过滤器：经典版（引擎内置模块 / 插件里的 PARAMS + TABLE）和 Hxv4 共用的一套。
//!
//! 参数是 22 字节的 PARAMS（三段操作码排列、选项、掩码、偏移）和 1024 个 u32 的控制表。引擎按它们用伪随机数
//! 生成 128 段机器码（每段不超过 128 字节，超了降一级深度、不倒回随机数重来），这里生成等价的指令序列来解释执行。
//! 一个成员的哈希（Hxv4 是 64 位的成员密钥）算出分界点和两边各一组：整段异或的字节、两个位置上再异或的字节。
//! 加密、解密是同一个运算。对不对由 XP3 索引里的 Adler-32 说了算。
//!
//! 参考 vnlens 的 `vnlens-crypto/src/cipher/hxv4/filter.rs`（MIT，改编自 xp3-brute）；
//! 经典版的依据是内置模块的 sub_10003100、sub_100051B0、sub_10001980、sub_10004C50。

use anyhow::{Result, ensure};

/// 控制表的 u32 个数。
pub const TABLE: usize = 1024;
/// PARAMS 至少这么长。
pub const PARAMS: usize = 22;
/// 生成的一段机器码的上限。
const CODE: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Op {
    /// 嵌套一层：存下暂存值，跑到 Stop，再取回。
    Enter,
    Stop,
    Store,
    // 二元：结果与暂存值。
    Add,
    Sub,
    ReverseSub,
    Mul,
    Shl,
    Shr,
    // 一元。
    Not,
    Neg,
    Inc,
    Dec,
    SwapBits,
    XorValue(u32),
    AddValue(u32),
    SubValue(u32),
    Lookup,
    // 叶子。
    Value(u32),
    Seed,
    Table(u32),
}

/// 一个生效的过滤器。
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Filter {
    table: Vec<u32>,
    lanes: Vec<Vec<Op>>,
    mask: u32,
    offset: u32,
    /// Hxv4：整个游戏的密钥，异或进成员密钥。
    holder: u64,
}

impl std::fmt::Debug for Filter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Filter(mask {:04X}, offset {:04X})", self.mask, self.offset)
    }
}

/// 分界点一边的参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Side {
    byte: u8,
    spots: [(u64, u8); 2],
}

/// 一个成员的状态。
#[derive(Debug, Clone, Copy)]
struct State {
    split: u64,
    prefix: [u8; 16],
    sides: [Side; 2],
}

/// 预计算好的单成员过滤状态：跨多次分段读取复用，避免重复解释执行 Cxdec VM。
#[derive(Debug, Clone, Copy)]
pub(crate) struct PreparedState(State);

impl PreparedState {
    #[inline]
    pub(crate) fn apply(&self, offset: u64, data: &mut [u8]) {
        self.0.apply(offset, data);
    }
}

/// 这 22 字节像不像 PARAMS：三段都是排列。
pub fn valid_params(p: &[u8]) -> bool {
    p.len() >= PARAMS
        && [(0, 8), (8, 6), (14, 3)].iter().all(|&(at, n)| {
            let mut v = p.get(at..at + n).unwrap_or_default().to_vec();
            v.sort_unstable();
            v.iter().copied().eq(0..n as u8)
        })
}

impl Filter {
    /// 给人看的参数：(mask, offset)。
    pub fn params(&self) -> (u32, u32) {
        (self.mask, self.offset)
    }

    /// 经典版。TABLE 的前 4096 字节是主表，后面可以有一张备用表（PARAMS[17] 的第 0 位决定异不异或上去）。
    pub fn classic(params: &[u8], table: &[u8]) -> Result<Self> {
        ensure!(valid_params(params), "{}", tr!("Cxdec 的 PARAMS 不对", "bad Cxdec PARAMS"));
        ensure!(table.len() >= TABLE * 4, "{}", tr!("Cxdec 的 TABLE 太短", "Cxdec TABLE is too short"));
        let (primary, alternate) = table.split_at(TABLE * 4);
        let mut primary = primary.to_vec();
        if params.get(17).is_some_and(|v| v & 1 != 0) {
            ensure!(
                alternate.len() >= TABLE * 4,
                "{}",
                trf!(
                    "Cxdec 的 PARAMS 要用备用表，TABLE 只有 {} 字节（应当至少 {}）",
                    "Cxdec PARAMS needs the alternate table, but TABLE has only {} bytes (at least {} expected)",
                    table.len(),
                    TABLE * 8
                )
            );
            primary.iter_mut().zip(alternate).for_each(|(a, b)| *a ^= b);
        }
        Self::new(params, &primary, 0, |lane, kind| if kind == 0 { Random::Lcg(lane) } else { Random::Mt(Box::new(Mt::new(lane))) })
    }

    /// Hxv4：控制表由密钥派生函数给出，`holder` 是整个游戏的密钥。
    pub fn hxv4(params: &[u8], table: &[u8], holder: u64) -> Result<Self> {
        ensure!(valid_params(params), "{}", tr!("Hxv4 的 PARAMS 不对", "bad Hxv4 PARAMS"));
        ensure!(table.len() == TABLE * 4, "{}", tr!("Hxv4 的控制表长度不对", "bad Hxv4 control table length"));
        Self::new(params, table, holder, Random::xoroshiro)
    }

    fn new(params: &[u8], table: &[u8], holder: u64, random: impl Fn(u32, u8) -> Random) -> Result<Self> {
        let le = |at: usize| u32::from(u16::from_le_bytes([params.get(at).copied().unwrap_or(0), params.get(at + 1).copied().unwrap_or(0)]));
        let kind = params.get(17).copied().unwrap_or(0) >> 7;
        let mut lanes = Vec::with_capacity(128);
        for lane in 0..128 {
            let mut r = random(lane, kind);
            let Some(ops) = generate(params, &mut r) else {
                anyhow::bail!("{}", tr!("Cxdec 的参数生成不出代码", "the Cxdec parameters do not generate code"));
            };
            lanes.push(ops);
        }
        let table = table.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        Ok(Self { table, lanes, mask: le(18), offset: le(20), holder })
    }

    fn eval(&self, value: u32) -> u64 {
        let Some(ops) = self.lanes.get((value & 0x7F) as usize) else { return 0 };
        let seed = value >> 7;
        u64::from(self.run(ops, seed)) | u64::from(self.run(ops, !seed)) << 32
    }

    fn run(&self, ops: &[Op], seed: u32) -> u32 {
        let table = |i: u32| self.table.get(i as usize).copied().unwrap_or(0);
        let (mut r, mut scratch) = (0u32, 0u32);
        // 每一层进入时的暂存值（生成器深度 1..=5，栈上定长数组零堆分配）；结果在层间直接传递。
        let mut saved = [0u32; 8];
        let mut sp = 0usize;
        for op in ops {
            match *op {
                Op::Enter => {
                    if let Some(slot) = saved.get_mut(sp) {
                        *slot = scratch;
                        sp += 1;
                    }
                }
                Op::Stop => {
                    if sp == 0 {
                        break;
                    }
                    sp -= 1;
                    scratch = saved[sp];
                }
                Op::Store => scratch = r,
                Op::Add => r = r.wrapping_add(scratch),
                Op::Sub => r = r.wrapping_sub(scratch),
                Op::ReverseSub => r = scratch.wrapping_sub(r),
                Op::Mul => r = r.wrapping_mul(scratch),
                Op::Shl => r <<= scratch & 15,
                Op::Shr => r >>= scratch & 15,
                Op::Not => r = !r,
                Op::Neg => r = r.wrapping_neg(),
                Op::Inc => r = r.wrapping_add(1),
                Op::Dec => r = r.wrapping_sub(1),
                Op::SwapBits => r = (r & 0x5555_5555) << 1 | (r & 0xAAAA_AAAA) >> 1,
                Op::XorValue(v) => r ^= v,
                Op::AddValue(v) => r = r.wrapping_add(v),
                Op::SubValue(v) => r = r.wrapping_sub(v),
                Op::Lookup => r = table(r & 1023),
                Op::Value(v) => r = v,
                Op::Seed => r = seed,
                Op::Table(i) => r = table(i),
            }
        }
        r
    }

    /// 经典版：按成员哈希预计算过滤状态，供多次分段读取复用。
    pub(crate) fn prepare_hash(&self, hash: u32) -> PreparedState {
        let side = |v: u64| Side::new(v, 1);
        PreparedState(State {
            split: u64::from(self.offset.wrapping_add(hash & self.mask)),
            prefix: [0; 16],
            sides: [side(self.eval(hash)), side(self.eval(hash ^ (hash >> 16)))],
        })
    }

    /// 经典版：按成员的哈希（Adler-32）过滤从 `offset` 开始的一段。
    pub fn apply_hash(&self, hash: u32, offset: u64, data: &mut [u8]) {
        self.prepare_hash(hash).apply(offset, data);
    }

    /// Hxv4：按成员密钥预计算过滤状态，供多次分段读取复用。`open` 时不掺整个游戏的密钥。
    pub(crate) fn prepare_key(&self, key: u64, open: bool) -> PreparedState {
        let key = if open { key } else { key ^ self.holder };
        let side = |v: u64| Side::new(v, 0xA5);
        let mut prefix = [0; 16];
        let mut cursor = !key;
        for chunk in prefix.as_chunks_mut::<8>().0 {
            cursor = !self.eval(cursor as u32);
            *chunk = cursor.to_be_bytes();
        }
        PreparedState(State {
            split: u64::from(self.offset.wrapping_add(self.mask & (key >> 16) as u32)),
            prefix,
            sides: [side(self.eval(key as u32)), side(self.eval((key >> 32) as u32))],
        })
    }

    /// Hxv4：按成员密钥过滤。`open` 时不掺整个游戏的密钥。
    pub fn apply_key(&self, key: u64, open: bool, offset: u64, data: &mut [u8]) {
        self.prepare_key(key, open).apply(offset, data);
    }
}

impl Side {
    /// `zero`：整段异或的字节是 0 时换成它。
    fn new(v: u64, zero: u8) -> Self {
        let (a, mut b) = (v >> 48, v >> 32 & 0xFFFF);
        if a == b {
            b += 1;
        }
        let byte = v as u8;
        Self { byte: if byte == 0 { zero } else { byte }, spots: [(a, (v >> 8) as u8), (b, (v >> 16) as u8)] }
    }
}

impl State {
    fn apply(&self, offset: u64, data: &mut [u8]) {
        let end = offset.saturating_add(data.len() as u64);
        for (i, x) in self.prefix.iter().enumerate() {
            if let Some(d) = (i as u64).checked_sub(offset).and_then(|p| data.get_mut(usize::try_from(p).ok()?)) {
                *d ^= x;
            }
        }
        let cut = usize::try_from(self.split.clamp(offset, end) - offset).unwrap_or(data.len());
        let (left, right) = data.split_at_mut(cut.min(data.len()));
        let [a, b] = self.sides;
        left.iter_mut().for_each(|x| *x ^= a.byte);
        right.iter_mut().for_each(|x| *x ^= b.byte);
        for (side, before) in [(a, true), (b, false)] {
            for (at, x) in side.spots {
                if (at < self.split) == before
                    && let Some(d) = at.checked_sub(offset).and_then(|p| data.get_mut(usize::try_from(p).ok()?))
                {
                    *d ^= x;
                }
            }
        }
    }
}

/// 代码生成器：和引擎一样的顺序取随机数，一样地算机器码长度。
struct Generator<'a> {
    params: &'a [u8],
    random: &'a mut Random,
    len: usize,
    ops: Vec<Op>,
}

/// 随机数选中了 PARAMS 里从 `at` 开始的第几个。
fn chosen(params: &[u8], at: usize, n: usize, value: u32) -> Option<usize> {
    params.get(at..at + n)?.iter().position(|&p| u32::from(p) == value)
}

impl Generator<'_> {
    fn grow(&mut self, n: usize) -> Option<()> {
        self.len += n;
        (self.len <= CODE).then_some(())
    }

    /// 一个操作：先算长度再发出。
    fn emit(&mut self, op: Op, n: usize) -> Option<()> {
        self.grow(n)?;
        self.ops.push(op);
        Some(())
    }

    /// 操作码 + 4 字节立即数：两次检查长度，中间取随机数。
    fn immediate(&mut self, opcode: usize) -> Option<u32> {
        self.grow(opcode)?;
        let v = self.random.next();
        self.grow(4)?;
        Some(v)
    }

    fn child(&mut self, depth: u32) -> Option<()> {
        if self.random.next() & 1 != 0 { self.binary(depth) } else { self.unary(depth) }
    }

    fn binary(&mut self, depth: u32) -> Option<()> {
        if depth <= 1 {
            return self.leaf();
        }
        self.emit(Op::Enter, 1)?;
        self.child(depth - 1)?;
        self.emit(Op::Store, 2)?;
        self.child(depth - 1)?;
        let v = self.random.next() % 6;
        let (op, n) = match chosen(self.params, 8, 6, v)? {
            0 => (Op::Add, 2),
            1 => (Op::Sub, 2),
            2 => (Op::ReverseSub, 4),
            3 => (Op::Mul, 3),
            4 => (Op::Shl, 9),
            _ => (Op::Shr, 9),
        };
        self.emit(op, n)?;
        self.emit(Op::Stop, 1)
    }

    fn unary(&mut self, depth: u32) -> Option<()> {
        if depth <= 1 {
            return self.leaf();
        }
        self.child(depth - 1)?;
        let v = self.random.next() & 7;
        match chosen(self.params, 0, 8, v)? {
            0 => self.emit(Op::Not, 2),
            1 => self.emit(Op::Neg, 2),
            2 => self.emit(Op::Inc, 1),
            3 => self.emit(Op::Dec, 1),
            4 => self.emit(Op::SwapBits, 21),
            5 => {
                let v = self.immediate(1)?;
                self.emit(Op::XorValue(v), 0)
            }
            6 => {
                let add = self.random.next() & 1 != 0;
                let v = self.immediate(1)?;
                self.emit(if add { Op::AddValue(v) } else { Op::SubValue(v) }, 0)
            }
            _ => self.emit(Op::Lookup, 13),
        }
    }

    fn leaf(&mut self) -> Option<()> {
        let v = self.random.next() % 3;
        match chosen(self.params, 14, 3, v)? {
            0 => {
                let v = self.immediate(1)?;
                self.emit(Op::Value(v), 0)
            }
            1 => self.emit(Op::Seed, 2),
            _ => {
                let v = self.immediate(7)? & 0x3FF;
                self.emit(Op::Table(v), 0)
            }
        }
    }
}

fn generate(params: &[u8], random: &mut Random) -> Option<Vec<Op>> {
    (1..=5u32).rev().find_map(|depth| {
        let mut g = Generator { params, random: &mut *random, len: 0, ops: Vec::new() };
        g.grow(9)?;
        g.binary(depth)?;
        g.emit(Op::Stop, 6)?;
        Some(g.ops)
    })
}

/// 代码生成用的伪随机数。
enum Random {
    Lcg(u32),
    Mt(Box<Mt>),
    /// xoroshiro128 的两种输出函数。
    Xoroshiro {
        s0: u64,
        s1: u64,
        plus: bool,
    },
}

impl Random {
    fn xoroshiro(lane: u32, kind: u8) -> Self {
        const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
        let mix = |v: u64| {
            let v = (v ^ (v >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let v = (v ^ (v >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            v ^ (v >> 31)
        };
        let base = u64::from(!lane) << 32 | u64::from(lane);
        Self::Xoroshiro { s0: mix(base.wrapping_add(GAMMA)), s1: mix(base.wrapping_add(GAMMA.wrapping_mul(2))), plus: kind == 0 }
    }

    fn next(&mut self) -> u32 {
        match self {
            Random::Lcg(s) => {
                let old = *s;
                *s = old.wrapping_mul(0x41C6_4E6D).wrapping_add(0x3039);
                *s ^ ((old << 16) ^ (old >> 16))
            }
            Random::Mt(mt) => mt.next(),
            Random::Xoroshiro { s0, s1, plus: true } => {
                let out = s0.wrapping_add(*s1).rotate_left(17).wrapping_add(*s0);
                *s1 ^= *s0;
                *s0 = s0.rotate_left(49) ^ *s1 ^ (*s1 << 21);
                *s1 = s1.rotate_left(28);
                out as u32
            }
            Random::Xoroshiro { s0, s1, plus: false } => {
                let out = s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
                *s1 ^= *s0;
                *s0 = s0.rotate_left(24) ^ *s1 ^ (*s1 << 16);
                *s1 = s1.rotate_left(37);
                out as u32
            }
        }
    }
}

/// MT19937 伪随机数生成器。
struct Mt {
    state: [u32; 624],
    at: usize,
}

impl Mt {
    fn new(seed: u32) -> Self {
        let mut state = [seed; 624];
        let mut last = seed;
        for (i, s) in state.iter_mut().enumerate().skip(1) {
            last = (last ^ (last >> 30)).wrapping_mul(1_812_433_253).wrapping_add(i as u32);
            *s = last;
        }
        Self { state, at: 624 }
    }

    fn get(&self, i: usize) -> u32 {
        self.state.get(i % 624).copied().unwrap_or(0)
    }

    fn next(&mut self) -> u32 {
        if self.at >= 624 {
            for i in 0..624 {
                let y = self.get(i) & 0x8000_0000 | self.get(i + 1) & 0x7FFF_FFFF;
                let v = self.get(i + 397) ^ (y >> 1) ^ if y & 1 != 0 { 0x9908_B0DF } else { 0 };
                if let Some(s) = self.state.get_mut(i) {
                    *s = v;
                }
            }
            self.at = 0;
        }
        let mut y = self.get(self.at);
        self.at += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9D2C_5680;
        y ^= (y << 15) & 0xEFC6_0000;
        y ^ (y >> 18)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 一份合法的参数和控制表。
    pub fn sample() -> (Vec<u8>, Vec<u8>) {
        let mut p: Vec<u8> = (0..8).rev().chain(0..6).chain([2, 0, 1]).collect();
        p.extend([0, 0xFF, 0x01, 0x40, 0x00]);
        let mut mt = Mt::new(7);
        (p, (0..TABLE).flat_map(|_| mt.next().to_le_bytes()).collect())
    }

    /// 要备用表而 TABLE 不够长：报错，不只异或一部分。
    #[test]
    fn alternate_table_must_be_whole() {
        let (mut p, t) = sample();
        p[17] |= 1;
        assert!(Filter::classic(&p, &t).is_err());
        assert!(Filter::classic(&p, &[t.clone(), t[..100].to_vec()].concat()).is_err());
        assert!(Filter::classic(&p, &[t.clone(), t.clone()].concat()).is_ok());
    }

    #[test]
    fn mt_matches_reference() {
        let mut mt = Mt::new(5489);
        assert_eq!((mt.next(), mt.next()), (3_499_211_612, 581_869_302));
    }

    #[test]
    fn filters_are_symmetric_and_seekable() {
        let (p, t) = sample();
        for filter in [Filter::classic(&p, &t).unwrap(), Filter::hxv4(&p, &t, 0x1234_5678_9ABC_DEF0).unwrap()] {
            let plain: Vec<u8> = (0..3000u32).map(|i| ((i * 31) >> 3) as u8).collect();
            let each = |f: &dyn Fn(u64, &mut [u8])| {
                let mut whole = plain.clone();
                f(0, &mut whole);
                assert_ne!(whole, plain);
                let mut parts = plain.clone();
                let mut at = 0;
                for n in [1, 3, 40, 500, 700, 1756] {
                    f(at, &mut parts[at as usize..at as usize + n]);
                    at += n as u64;
                }
                assert_eq!(parts, whole);
                f(0, &mut whole);
                assert_eq!(whole, plain);
            };
            for hash in [0, 1, 0xDEAD_BEEF, 0x0102_0304] {
                each(&|o, d| filter.apply_hash(hash, o, d));
                each(&|o, d| filter.apply_key(u64::from(hash) << 21 | 5, hash & 1 == 0, o, d));
            }
        }
    }

    #[test]
    fn bad_parameters_are_refused() {
        let (mut p, t) = sample();
        assert!(Filter::classic(&p, &t[1..]).is_err() && Filter::classic(&p[..21], &t).is_err());
        p[0] = p[1];
        assert!(Filter::classic(&p, &t).is_err());
    }
}
