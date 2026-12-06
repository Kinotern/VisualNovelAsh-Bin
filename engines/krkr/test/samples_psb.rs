//! 样本：PSB 解析→写→再解析、文本形式往返；剧本取条目、写回；PIMG 列图层。
//! 环境变量 `PSB_ALL` 有值时大文件也全看（缺省每个封包抽几个），`PSB_ONLY` 只看名字含它的封包。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::Mutex;

use rayon::prelude::*;

use crate::keys::{self, Found};
use crate::pimg::{self, Pimg};
use crate::psb::{self, Psb, Value};
use crate::samples;
use crate::scn::{self, Kind};
use crate::xp3::Archive;

/// 大的、主要是资源块的文件：每个封包抽几个。
const LARGE: u64 = 2 << 20;
const PICK: usize = 5;

/// 一个游戏的全部封包；自己推不出过滤器的用同游戏别的封包推出来的。
fn archives(game: &Path) -> Vec<Archive> {
    let (mut found, _) = keys::recover(game);
    let mut out = Vec::new();
    for p in samples::archives(game) {
        let Ok(a) = Archive::open(&p, &found) else { continue };
        if let Some(s) = &a.scheme
            && !found.iter().any(|f| f.scheme.same(s))
        {
            found.push(Found { scheme: s.clone(), from: a.name() });
        }
        out.push(a);
    }
    let again = |a: Archive| if a.scheme.is_some() { a } else { Archive::open(&a.path, &found).unwrap_or(a) };
    out.into_iter().map(again).collect()
}

/// 封包里的 PSB 成员：按内容认（省时间，明显是别的格式的扩展名跳过；名字是哈希的大封包先抽看，一个都没有就跳过）。
fn psbs(a: &Archive) -> Vec<usize> {
    const OTHER: &str =
        " ogg opus wav png tlg jpg webp mpg wmv mp4 webm ks tjs txt csv asd sli ttf otf tft ini stand dic bmp cur ma func anm pbd jtbl dll ico ";
    let ext = |i: usize| a.entries[i].name.rsplit_once('.').map_or(String::new(), |x| x.1.to_lowercase());
    let fit = |i: &usize| !a.entries[*i].notice && (41..=64 << 20).contains(&a.entries[*i].size) && !OTHER.contains(&format!(" {} ", ext(*i)));
    let mut list: Vec<usize> = (0..a.entries.len()).filter(fit).collect();
    // 按存放的顺序读，机械盘快些。
    list.sort_by_key(|&i| a.entries[i].segments.first().map_or(0, |s| s.offset));
    let is = |i: usize| a.head(i, 8).is_ok_and(|h| psb::is_psb(&h));
    if a.is_hxv4() && list.len() > 400 && !list.iter().step_by(list.len() / 100).any(|&i| is(i)) {
        return Vec::new();
    }
    list.retain(|&i| is(i));
    list
}

/// 大的、主要是资源块的只抽几个；剧本（没有资源块）全看。
fn thin(a: &Archive, list: Vec<usize>) -> Vec<usize> {
    if std::env::var_os("PSB_ALL").is_some() {
        return list;
    }
    let heavy = |i: usize| {
        let size = a.entries[i].size;
        // 资源块数据的位置；没有资源块时就在文件末尾。
        let data = a.head(i, 40).ok().and_then(|h| crate::io::u32_at(&h, 32)).map_or(0, u64::from);
        size > LARGE && data < size
    };
    let (big, mut rest): (Vec<usize>, Vec<usize>) = list.into_iter().partition(|&i| heavy(i));
    rest.extend(big.iter().step_by(big.len().div_ceil(PICK).max(1)));
    rest
}

/// 两棵树第一处不同的位置。`skip` 里的位置不看。
fn differs(a: &Value, b: &Value, path: &str, skip: &HashSet<String>) -> Option<String> {
    if skip.contains(path) {
        return None;
    }
    match (a, b) {
        (Value::List(x), Value::List(y)) if x.len() == y.len() => {
            x.iter().zip(y).enumerate().find_map(|(i, (a, b))| differs(a, b, &format!("{path}[{i}]"), skip))
        }
        (Value::Dict(x), Value::Dict(y)) if x.len() == y.len() => x.iter().zip(y).find_map(|((k, a), (l, b))| {
            let path = format!("{path}.{k}");
            if k == l { differs(a, b, &path, skip) } else { Some(path) }
        }),
        _ => (a != b).then(|| path.to_owned()),
    }
}

/// 剧本：取条目、全部正文改掉、写回再读。返回各种条目的个数和计算的字数、去控制符文本不匹配原来的条数。
fn script(p: &Psb, name: &str) -> (BTreeMap<Kind, usize>, usize) {
    let list = scn::entries(p).unwrap();
    let mut kinds = BTreeMap::new();
    let mut odd = 0;
    for e in &list {
        *kinds.entry(e.kind).or_default() += 1;
        if e.kind == Kind::Msg
            && let Some(Value::List(r)) = p.root.pick(&e.path[..e.path.len() - 1])
            && matches!(r.get(2), Some(Value::Int(..)))
        {
            let text = |i: usize| r.get(i).and_then(Value::as_str);
            let same = r[2].as_int() == scn::length(&e.text).ok().map(|n| n as i64)
                && text(3).is_none_or(|s| scn::plain(&e.text, true).is_ok_and(|x| x == s))
                && text(4).is_none_or(|s| scn::plain(&e.text, false).is_ok_and(|x| x == s));
            odd += usize::from(!same);
        }
    }
    // 每条正文都要取到。
    let texts: usize = p.get("scenes").and_then(Value::list).unwrap().iter().map(|s| s.get("texts").and_then(Value::list).map_or(0, <[Value]>::len)).sum();
    let got: BTreeSet<_> = list.iter().filter(|e| e.kind == Kind::Msg).map(|e| (e.scene, e.index)).collect();
    assert_eq!(got.len(), texts, "{name}");
    // 控制符看不懂的（编译器的写法对不上）改不了，不改。
    let messages = list.iter().filter(|e| e.kind == Kind::Msg && scn::length(&e.text).is_ok()).enumerate();
    let changes: BTreeMap<_, _> = messages.map(|(i, e)| (e.path.clone(), format!("译文 {i}\\n%120;{}", e.text.len()))).collect();
    let mut q = p.clone();
    scn::apply(&mut q, &changes).unwrap();
    let q = Psb::parse(&q.build().unwrap()).unwrap();
    let after = scn::entries(&q).unwrap();
    assert_eq!(after.len(), list.len(), "{name}");
    for (a, b) in list.iter().zip(&after) {
        assert_eq!((&a.path, a.kind, &a.speaker, &a.disp, &a.voice), (&b.path, b.kind, &b.speaker, &b.disp, &b.voice), "{name}");
        assert_eq!(&b.text, changes.get(&b.path).unwrap_or(&a.text), "{name}");
    }
    // 语言记录（正文连同由它算出来的几项）以外全都不变。
    let records: HashSet<String> = changes.keys().map(|p| p[..p.len() - 1].iter().map(ToString::to_string).collect()).collect();
    assert_eq!(differs(&p.root, &q.root, "", &records), None, "{name}");
    (kinds, odd)
}

/// 图层图：图层都在树里、混合模式都认识、要画的层都有图。
fn layers(p: &Psb, name: &str) {
    fn count(n: &[pimg::Node]) -> usize {
        n.iter().map(|n| 1 + count(&n.children)).sum()
    }
    let m = Pimg::parse(p).unwrap();
    assert_eq!(count(&m.tree()), m.layers.len(), "{name}");
    let bad: Vec<_> = m.layers.iter().filter(|l| pimg::blend_name(l.blend).is_none()).map(|l| (&l.name, l.blend)).collect();
    let lost: Vec<_> = m.layers.iter().filter(|l| l.kind == 0 && l.id > 0 && l.resource.is_none()).map(|l| &l.name).collect();
    assert!(bad.is_empty() && lost.is_empty(), "{name} {bad:?} {lost:?}");
    assert!((0..m.layers.len()).any(|i| m.bytes(p, i).is_some()), "{name}");
}

#[derive(Default)]
struct Stat {
    kinds: BTreeMap<String, usize>,
    texts: BTreeMap<Kind, usize>,
    odd: usize,
    same: usize,
    failed: Vec<String>,
}

fn check(name: &str, b: &[u8], stat: &Mutex<Stat>) {
    let p = match Psb::parse(b) {
        Ok(p) => p,
        Err(e) => return stat.lock().unwrap().failed.push(format!("{name}: {e:#}")),
    };
    let c = p.build().unwrap();
    let q = Psb::parse(&c).unwrap();
    assert!(q.root == p.root && q.resources == p.resources && q.extras == p.extras, "{name}");
    assert_eq!((q.version, q.flags, q.shell, q.crypt), (p.version, p.flags, p.shell, p.crypt), "{name}");
    assert!(p.from_text(&p.to_text()).unwrap().root == p.root, "{name}");
    let mut kind = "other";
    let (mut texts, mut odd) = (BTreeMap::new(), 0);
    if scn::is_scn(&p) {
        kind = "scn";
        (texts, odd) = script(&p, name);
    } else if pimg::is_pimg(&p) {
        kind = "pimg";
        layers(&p, name);
    } else if p.get("object").is_some() {
        kind = "motion";
    }
    let shell = if p.shell == psb::Shell::None { "" } else { " mdf" };
    let crypt = if p.crypt.is_some() { " crypt" } else { "" };
    let same = psb::unwrap_shell(b).unwrap().1 == psb::unwrap_shell(&c).unwrap().1;
    let mut s = stat.lock().unwrap();
    *s.kinds.entry(format!("{kind} v{}{shell}{crypt}", p.version)).or_default() += 1;
    texts.into_iter().for_each(|(k, n)| *s.texts.entry(k).or_default() += n);
    s.odd += odd;
    s.same += usize::from(same);
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn psb_samples() {
    let start = std::time::Instant::now();
    let only = std::env::var("PSB_ONLY").unwrap_or_default();
    let mut total = 0;
    for g in samples::games() {
        println!("{}", g.display());
        for a in archives(&g).into_iter().filter(|a| a.name().contains(&only)) {
            if a.scheme.is_none() {
                println!("   {} {:?}", a.name(), a.problems);
                continue;
            }
            let all = psbs(&a);
            let n = all.len();
            let list = thin(&a, all);
            if list.is_empty() {
                continue;
            }
            let stat = Mutex::new(Stat::default());
            list.par_iter().for_each(|&i| check(&a.entries[i].name, &a.read(i).unwrap(), &stat));
            let s = stat.into_inner().unwrap();
            println!("   {} PSB {n} 看 {} 逐字节相同 {} {:?} {:?} 派生不匹配 {} {:?}", a.name(), list.len(), s.same, s.kinds, s.texts, s.odd, start.elapsed());
            assert!(s.failed.is_empty(), "{:#?}", s.failed);
            total += list.len();
        }
    }
    assert!(total > 0);
}
