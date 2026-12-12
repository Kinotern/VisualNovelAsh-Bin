//! 一张图由哪些部分拼成，怎么拼：
//!
//! * 普通图片：一部分；
//! * PIMG、图层表（见 [`sheet`]）：各图层，按文件里写的显示状态，或者按立绘定义（见 [`crate::sinfo`]）选的；
//! * `.dref`：照游戏的 `diffimage2.tjs`（改写的 `Layer.loadImages`）：第一行是底图，第二行是差分，第三、四行是差分的位置
//!   （差分的图自己带位移——PNG 的 oFFs、TLG 的标签 `offs_x`、`offs_y`——的用它的）；画布是底图，差分按透明度叠上去；
//! * `.pos`：照游戏的 `override.tjs`（改写的 `KAGLayer.loadImages`）：`[底图, a, b]`，画布是底图，这张图原样拷贝
//!   （`faceCopyFunc` 是 `copyRect`）到左 b、上 a 的地方。
//!
//! 名字没写扩展名的照引擎补上它认的图片扩展名去找（靠踩：几个都在就报错）。

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};

use crate::game::{Game, ext_of};
use crate::images::{self, Image};
use crate::ops::{self, Kind};
use crate::pimg::{Blend, draw};
use crate::psb::Psb;
use crate::tjsdata::{self, Data};
use crate::{sheet, text, xp3};

/// 引擎认的图片扩展名（`TVPLoadGraphic` 内核登记表，统一引用 [`crate::override_rules::CORE_IMAGE_EXTS`]）。
/// 没写扩展名的名字逐个补上去找；只能有一个在。
/// 留着多少个解析好的 PSB（连着看同一个立绘或批量查询分层 CG 详情时不用反复重解）。
const KEEP: usize = 12;
/// 部分的混合方式：原样拷贝（最下面一张，`copyRect`）。
pub(crate) const COPY: i64 = -1;
/// 普通的按透明度叠（`omAlpha`）。
const ALPHA: i64 = 2;

/// 图在哪。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Place {
    Member(usize, usize),
    /// PSB 成员里的资源（根字典的键）。
    Resource(usize, usize, String),
}

/// 拼图的一部分。
#[derive(Debug, Clone)]
pub struct Part {
    pub name: String,
    pub left: i64,
    pub top: i64,
    pub size: (u32, u32),
    pub(crate) opacity: u8,
    /// TVPLayerType，或者 [`COPY`]。
    pub(crate) blend: i64,
    pub(crate) place: Place,
}

impl Part {
    /// PSB 里的图片资源的键（去扩展名）。
    pub fn image_key(&self) -> Option<&str> {
        match &self.place {
            Place::Resource(_, _, k) => Some(k.rsplit_once('.').map_or(k.as_str(), |x| x.0)),
            Place::Member(..) => None,
        }
    }

    /// 单独的图片成员。
    pub fn member(&self) -> Option<(usize, usize)> {
        match self.place {
            Place::Member(a, i) => Some((a, i)),
            Place::Resource(..) => None,
        }
    }
}

/// 一张图的拼法：画布和各部分（从下往上）。
#[derive(Debug, Clone)]
pub struct Plan {
    pub width: u32,
    pub height: u32,
    pub parts: Vec<Part>,
}

/// 解析好的一个 PSB：(封包, 成员, 汉化标记) 和内容。
type Kept = ((usize, usize), (bool, Option<(u128, u64)>), Arc<Psb>);

/// 解析好的 PSB 的缓存。
#[derive(Default)]
pub struct Cache(Mutex<VecDeque<Kept>>);

impl Cache {
    /// 清空缓存（游戏实例重建后避免命中旧封包下标或过期汉化图）。
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }

    pub fn psb(&self, game: &Game, a: usize, i: usize) -> Result<Arc<Psb>> {
        let tag = game.picture_tag(a, i);
        let lock = || self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, _, p)) = lock().iter().find(|(k, t, _)| *k == (a, i) && *t == tag) {
            return Ok(p.clone());
        }
        let p = Arc::new(game.parse_psb(&game.picture(a, i)?)?);
        let mut list = lock();
        list.retain(|(k, _, _)| *k != (a, i));
        list.push_back(((a, i), tag, p.clone()));
        if list.len() > KEEP {
            list.pop_front();
        }
        Ok(p)
    }
}

/// 图自己带的位移（引擎读图给的 `offs_x`、`offs_y`）：TLG 的标签、PNG 的 oFFs；没有的给 None，写坏了报错。
fn offset(b: &[u8]) -> Result<Option<(i64, i64)>> {
    match images::detect(b) {
        Some(images::Format::Tlg) => {
            let tags = crate::tlg::tags(b)?;
            let get = |k: &str| -> Result<Option<i64>> {
                tags.get(k).map(|v| v.trim().parse().with_context(|| trf!("TLG 的标签 {k}={v} 不是整数", "TLG tag {k}={v} is not an integer"))).transpose()
            };
            Ok(match (get("offs_x")?, get("offs_y")?) {
                (None, None) => None,
                (x, y) => Some((x.unwrap_or_default(), y.unwrap_or_default())),
            })
        }
        Some(images::Format::Png) => images::png_offset(b),
        _ => Ok(None),
    }
}

/// 按名字找图片成员：写了扩展名的照写的；没写的补上引擎认的扩展名去找。
/// 当多个不同扩展名的同名图并存（如补丁包用 `.tlg` 覆盖原封包的 `.png`）时，按自动搜索路径挂载优先级（后挂上的补丁包优先）裁决；
/// 只有同一挂载层级仍无法区分时才报错。
pub fn find_image(game: &Game, name: &str) -> Result<Option<(usize, usize)>> {
    if !ext_of(name).is_empty() {
        return Ok(game.find(name));
    }
    let found: Vec<(&str, (usize, usize))> =
        crate::override_rules::CORE_IMAGE_EXTS.iter().filter_map(|e| Some((*e, game.find(&format!("{name}.{e}"))?))).collect();
    match found.as_slice() {
        [] => Ok(None),
        [(_, at)] => Ok(Some(*at)),
        many => {
            let best_rank = many.iter().map(|&(_, (a, i))| game.mount_rank(a, i)).max().unwrap_or(0);
            let mut winners: Vec<(&str, (usize, usize))> = Vec::new();
            for &(e, at @ (a, i)) in many {
                if game.mount_rank(a, i) == best_rank && !winners.iter().any(|(_, existing)| *existing == at) {
                    winners.push((e, at));
                }
            }
            if let [(_, at)] = winners.as_slice() {
                return Ok(Some(*at));
            }
            let list: Vec<String> = winners.iter().map(|(e, _)| format!("{name}.{e}")).collect();
            bail!(
                "{}",
                trf!("{name} 没写扩展名，有几个同名的图：{}（引擎取哪个没有依据）", "{name} has no extension and several pictures match: {}", list.join("、"))
            )
        }
    }
}

/// 一个成员的拼法；不是图的给 None。
pub fn plan(game: &Game, cache: &Cache, a: usize, i: usize) -> Result<Option<Plan>> {
    let arc = game.archive(a)?;
    let name = arc.entry(i)?.name.clone();
    match ops::detect_member(&name, &arc.head(i, 64)?) {
        Kind::Image(_) => {
            let pos = position(game, &name)?;
            let own = member_part(game, &name, a, i)?;
            let Some((base, top, left)) = pos else { return Ok(Some(alone(own))) };
            let under = member_part(game, &game.archive(base.0)?.entry(base.1)?.name, base.0, base.1)?;
            Ok(Some(Plan { width: under.size.0, height: under.size.1, parts: vec![under, Part { left, top, blend: COPY, ..own }] }))
        }
        Kind::Psb | Kind::DataPack => layered(game, cache, a, i),
        Kind::Text if sheet::is_table(game, a, i)? => layered(game, cache, a, i),
        Kind::Text if ext_of(&name) == "dref" => {
            let mut visited = HashSet::from([(a, i)]);
            dref(game, cache, &text::decode(&arc.read(i)?, game.encoding)?.text, &mut visited).with_context(|| name).map(Some)
        }
        _ => Ok(None),
    }
}

/// 仅当普通图片成员存在同名 `.pos` 叠图定义时返回拼法；无 `.pos` 时零磁盘读取直接返回 `None`。
pub(crate) fn pos_plan(game: &Game, a: usize, i: usize) -> Result<Option<Plan>> {
    let arc = game.archive(a)?;
    let name = arc.entry(i)?.name.clone();
    let Some((base, top, left)) = position(game, &name)? else { return Ok(None) };
    let own = member_part(game, &name, a, i)?;
    let under = member_part(game, &game.archive(base.0)?.entry(base.1)?.name, base.0, base.1)?;
    Ok(Some(Plan { width: under.size.0, height: under.size.1, parts: vec![under, Part { left, top, blend: COPY, ..own }] }))
}

/// KAG 角色的完整身体图与独立脸部 PNG：脸图的像素坐标相对身体画布原点，
/// 只有文件本身带 `offs_x` / `offs_y` 时才平移。
pub(crate) fn face_plan(game: &Game, body: (usize, usize), face: (usize, usize)) -> Result<Plan> {
    let body_name = &game.archive(body.0)?.entry(body.1)?.name;
    let face_name = &game.archive(face.0)?.entry(face.1)?.name;
    let mut under = member_part(game, body_name, body.0, body.1)?;
    let mut over = member_part(game, face_name, face.0, face.1)?;
    let face_bytes = game.picture(face.0, face.1)?;
    let (left, top) = offset(&face_bytes)?.unwrap_or((0, 0));
    under.blend = COPY;
    over.left = left;
    over.top = top;
    Ok(Plan { width: under.size.0, height: under.size.1, parts: vec![under, over] })
}

/// 只有一张图：原样。
fn alone(p: Part) -> Plan {
    Plan { width: p.size.0, height: p.size.1, parts: vec![Part { left: 0, top: 0, blend: COPY, ..p }] }
}

/// 有图层的：照游戏的默认显示状态（文件里写的，一次只显示一层的层组只留一层，见 [`crate::layered::default_own`]）。
fn layered(game: &Game, cache: &Cache, a: usize, i: usize) -> Result<Option<Plan>> {
    let Some(s) = sheet::open(game, cache, a, i)? else { return Ok(None) };
    let name = game.archive(a)?.entry(i)?.name.clone();
    let own = match crate::viewer::default_cg_own(game, &s.pimg, &name) {
        Some(own) => own,
        None => crate::layered::default_own(game, &s.pimg)?,
    };
    s.plan(game, &s.pimg.shown_with(&own)).map(Some)
}

fn part(name: &str, place: Place, b: &[u8]) -> Result<Part> {
    let size = images::size(b).with_context(|| trf!("{name} 不是支持的图片格式", "{name} is not a known image"))?;
    Ok(Part { name: name.to_owned(), left: 0, top: 0, size, opacity: 255, blend: ALPHA, place })
}

fn member_part(game: &Game, name: &str, a: usize, i: usize) -> Result<Part> {
    let head = game.picture_head(a, i, 4096)?;
    if let Some(size) = images::size(&head) {
        return Ok(Part { name: name.to_owned(), left: 0, top: 0, size, opacity: 255, blend: ALPHA, place: Place::Member(a, i) });
    }
    part(name, Place::Member(a, i), &game.picture(a, i)?)
}

/// `.dref` 里的一个名字：`psb://包/键`（`.dpak` 是装着图片资源的 PSB），或者图片成员。连同图自己带的位移。
fn linked(game: &Game, cache: &Cache, line: &str) -> Result<(Part, Option<(i64, i64)>)> {
    let line = line.trim();
    let missing = || trf!("找不到 {line}", "{line} not found");
    let Some((pack, key)) = crate::game::parse_psb_ref(line) else {
        let (a, i) = find_image(game, line)?.with_context(missing)?;
        let b = game.picture(a, i)?;
        return Ok((part(line, Place::Member(a, i), &b)?, offset(&b)?));
    };
    let (a, i) = game.find(pack).with_context(missing)?;
    let psb = cache.psb(game, a, i)?;
    let found = psb.root.dict().unwrap_or_default().iter().find(|(k, _)| xp3::normal(k) == xp3::normal(key)).with_context(missing)?;
    let b = psb.resource(&found.1).with_context(missing)?;
    Ok((part(key, Place::Resource(a, i, found.0.clone()), b)?, offset(b)?))
}

/// `.dref` 第 1 行若是另一份 `.dref`（照 `diffimage2.tjs` 递归调用 `Layer.loadImages`，允许写 `.dref` 或省略扩展名）：找出来。
fn chained_dref(game: &Game, line: &str) -> Option<(usize, usize)> {
    let s = line.trim();
    if s.is_empty() || crate::game::parse_psb_ref(s).is_some() {
        return None;
    }
    if ext_of(s) == "dref" {
        return game.find(s);
    }
    if find_image(game, s).ok().flatten().is_some() {
        return None;
    }
    let stem = s.rsplit_once('.').map_or(s, |x| x.0);
    game.find(&format!("{stem}.dref"))
}

/// `.dref`：底图、差分、差分的位置（`[].load` 一行一项，`+` 转成数）；底图可链式引用另一份 `.dref`（上限 100 层防循环，照 `diffimage2.tjs`）。
fn dref(game: &Game, cache: &Cache, t: &str, visited: &mut HashSet<(usize, usize)>) -> Result<Plan> {
    let lines: Vec<&str> = t.trim_start_matches('\u{FEFF}').lines().collect();
    let used = lines.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |n| n + 1);
    ensure!(
        (1..=4).contains(&used),
        "{}",
        trf!(".dref 有 {used} 行（引擎只用前四行：底图、差分、x、y）", ".dref has {used} lines (the engine uses base, diff, x, y)")
    );
    let item = |n: usize| lines.get(n).copied().unwrap_or_default().trim();
    let mut plan = if let Some((da, di)) = chained_dref(game, item(0)) {
        ensure!(visited.len() < 100 && visited.insert((da, di)), "{}", trf!(".dref 存在循环引用：{}", "cyclic .dref reference: {}", item(0)));
        let sub = text::decode(&game.archive(da)?.read(di)?, game.encoding)?.text;
        dref(game, cache, &sub, visited).with_context(|| item(0).to_owned())?
    } else {
        let (base, _) = linked(game, cache, item(0))?;
        alone(base)
    };
    if item(1).is_empty() {
        return Ok(plan);
    }
    let number = |n: usize| -> Result<i64> {
        let s = item(n);
        if s.is_empty() { Ok(0) } else { s.parse().with_context(|| trf!(".dref 第 {} 行不是整数：{s}", ".dref line {} is not an integer: {s}", n + 1)) }
    };
    let (diff, own) = linked(game, cache, item(1))?;
    let (left, top) = match own {
        Some(at) => at,
        None => (number(2)?, number(3)?),
    };
    plan.parts.push(Part { left, top, ..diff });
    Ok(plan)
}

/// 叠在哪：底图的成员、上、左。
type Position = ((usize, usize), i64, i64);

/// 同名的 `.pos`：`[底图, a, b]`。没有 `.pos` 的给 None；写坏了、底图找不到、底图是自己的报错。
fn position(game: &Game, name: &str) -> Result<Option<Position>> {
    let Some(stem) = name.rsplit_once('.').map(|x| x.0) else { return Ok(None) };
    let Some((a, i)) = game.find(&format!("{stem}.pos")) else { return Ok(None) };
    let t = text::decode(&game.archive(a)?.read(i)?, game.encoding)?;
    let at = || trf!("{stem}.pos", "{stem}.pos");
    let (base, top, left) = parse_pos(&t.text).with_context(at)?;
    let found = find_image(game, &base)?.with_context(|| trf!("{stem}.pos 的底图 {base} 找不到", "base picture {base} of {stem}.pos not found"))?;
    let own = game.archive(found.0)?.entry(found.1)?.name == name;
    ensure!(!own, "{}", trf!("{stem}.pos 的底图是自己", "the base picture of {stem}.pos is the picture itself"));
    Ok(Some((found, top, left)))
}

/// `[底图, a, b]`：底图、上（a）、左（b）。
fn parse_pos(t: &str) -> Result<(String, i64, i64)> {
    let d = tjsdata::parse(t)?;
    let shape = || tr!(".pos 应当是 [底图, 数, 数]", ".pos should be [base, number, number]");
    let Data::Array(list) = d else { bail!("{}", shape()) };
    match list.as_slice() {
        [Data::Str(base), Data::Int(a), Data::Int(b)] => Ok((base.clone(), *a, *b)),
        _ => bail!("{}", shape()),
    }
}

/// 一部分的图（自己的大小）。
pub fn part_image(game: &Game, cache: &Cache, p: &Part) -> Result<Image> {
    let decoded = match &p.place {
        Place::Member(a, i) => images::decode(&game.picture(*a, *i)?),
        Place::Resource(a, i, key) => {
            let psb = cache.psb(game, *a, *i)?;
            images::decode(psb.get(key).and_then(|v| psb.resource(v)).with_context(|| key.clone())?)
        }
    };
    decoded.with_context(|| p.name.clone())
}

/// `.dpak` 资源的标签和依据：引用它的 `.dref`（`cg001_01 · 差分（dpak 资源 0fb511b9…）`）。不是 `.dpak` 资源、没有 `.dref` 引用的给 None。
pub fn dpak_label(game: &Game, p: &Part) -> Result<Option<(String, String)>> {
    let Place::Resource(a, i, key) = &p.place else { return Ok(None) };
    let pack = game.archive(*a)?.entry(*i)?.name.clone();
    let pack_leaf = crate::game::leaf_of(&pack).to_owned();
    let Some(refs) = game.dpak_refs()?.get(&(xp3::normal(&pack_leaf), xp3::normal(key))) else { return Ok(None) };
    let stem = |n: &str| {
        let leaf = crate::game::leaf_of(n);
        leaf.rsplit_once('.').map_or(leaf, |x| x.0).to_owned()
    };
    let role = |n: usize| if n == 0 { tr!("底图", "base") } else { tr!("差分", "difference") };
    let mut who: Vec<String> = refs.iter().map(|(d, n)| format!("{} · {}", stem(d), role(*n))).collect();
    who.dedup();
    let more = who.len().saturating_sub(2);
    who.truncate(2);
    let mut head = who.join(tr!("、", ", "));
    if more > 0 {
        head += &trf!(" 等 {} 处", " and {} more", more + 2);
    }
    let k = key.rsplit_once('.').map_or(key.as_str(), |x| x.0);
    let short = match k.get(..8) {
        Some(h) if k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit()) => format!("{h}…"),
        _ => key.clone(),
    };
    let label = trf!("{head}（dpak 资源 {short}）", "{head} (dpak resource {short})");
    let list: Vec<String> = refs.iter().map(|(d, n)| trf!("{d} 第 {} 行", "{d} line {}", n + 1)).collect();
    let note = trf!(
        "{pack} 里的资源 {key}：键就是图在包里的名字（.dref 写作 psb://{pack_leaf}/{key}，diffimage2.tjs 照写的键取图），不是没恢复的哈希名；引用它的是 {}",
        "resource {key} of {pack}: the key is the picture's own name in the pack (the .dref writes psb://{pack_leaf}/{key} and diffimage2.tjs fetches that key), not an unrecovered hash; referenced by {}",
        list.join(tr!("、", ", "))
    );
    Ok(Some((label, note)))
}

/// 一部分在哪，给人看。
pub fn source(game: &Game, p: &Part) -> String {
    let member = |a: usize, i: usize| {
        let arc = game.archives.get(a);
        let name = arc.and_then(|x| x.entries.get(i)).map(|e| e.name.replace('/', "\\")).unwrap_or_default();
        format!("{}\\{name}", arc.map(|x| game.rel(&x.path)).unwrap_or_default())
    };
    match &p.place {
        Place::Member(a, i) => member(*a, *i),
        Place::Resource(a, i, key) => format!("{} : {key}", member(*a, *i)),
    }
}

/// 拼出来。图的大小和拼法里记的不一样的报错。
pub fn render(game: &Game, cache: &Cache, plan: &Plan) -> Result<Image> {
    if let [only] = plan.parts.as_slice()
        && (only.left, only.top, only.blend) == (0, 0, COPY)
        && only.size == (plan.width, plan.height)
    {
        let i = part_image(game, cache, only)?;
        ensure!((i.width, i.height) == only.size, "{}", trf!("{} 的大小变了", "the size of {} changed", only.name));
        return Ok(i);
    }
    let mut out = vec![0u8; plan.width as usize * plan.height as usize * 4];
    for p in &plan.parts {
        let img = part_image(game, cache, p)?;
        ensure!((img.width, img.height) == p.size, "{}", trf!("{} 的大小变了", "the size of {} changed", p.name));
        let mode = if p.blend == COPY { None } else { Some(Blend::new(p.blend).with_context(|| p.name.clone())?) };
        draw(&mut out, (plan.width, plan.height), (&img.rgba, img.width, img.height), (p.left, p.top), mode, p.opacity)?;
    }
    Ok(Image { width: plan.width, height: plan.height, rgba: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions() {
        assert_eq!(parse_pos("[\n string \"st01\",\n int 210,\n int -3\n]").unwrap(), ("st01".to_owned(), 210, -3));
        assert_eq!(parse_pos("(const) [\"st01\", 617, 898]").unwrap(), ("st01".to_owned(), 617, 898));
        assert!(parse_pos("nothing").is_err() && parse_pos("[\"a\"]").is_err());
    }

    #[test]
    fn pictures_are_stacked() {
        let t = crate::game::tests::make("compose");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let c = Cache::default();
        let open = |n: &str| {
            let (a, i) = g.find(n).unwrap();
            plan(&g, &c, a, i).unwrap()
        };
        // 普通图。
        let p = open("room.png").unwrap();
        assert_eq!((p.width, p.height, p.parts.len()), (2, 2, 1));
        // dref：差分按 oFFs 错开，画布是底图。
        let p = open("ev01.dref").unwrap();
        assert_eq!((p.width, p.height, p.parts.len(), p.parts[1].left), (2, 2, 2, 1));
        let i = render(&g, &c, &p).unwrap();
        assert_eq!((&i.rgba[..4], &i.rgba[4..8]), (&[10, 20, 30, 255][..], &[200, 0, 0, 255][..]));
        assert!(source(&g, &p.parts[1]).ends_with("ev01.dpak : b.png"));
        // pos：脸拷到身体上（左是第三项、上是第二项）。
        let p = open("st01b.png").unwrap();
        assert_eq!((p.parts.len(), p.parts[1].left, p.parts[1].top, p.parts[1].blend), (2, 1, 1, COPY));
        // PIMG 和立绘定义。
        let names = |p: &Plan| p.parts.iter().map(|x| x.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&open("ch_a.pimg").unwrap()), ["制服", "笑"]);
        assert!(open("a.ks").is_none());
    }

    #[test]
    fn chained_dref_and_cycle_guard() {
        let dir = crate::samples::TempDir::new("compose-chain");
        let base_png = crate::images::to_png(&Image { width: 2, height: 2, rgba: [10, 20, 30, 255].repeat(4) }).unwrap();
        let d1_png = crate::images::to_png(&Image { width: 1, height: 1, rgba: vec![200, 0, 0, 255] }).unwrap();
        let d2_png = crate::images::to_png(&Image { width: 1, height: 1, rgba: vec![0, 200, 0, 255] }).unwrap();
        let dref1 = b"base.png\r\nd1.png\r\n1\r\n0\r\n";
        let dref2 = b"step1\r\nd2.png\r\n0\r\n1\r\n";
        let cyc_a = b"cyc_b.dref\r\nd1.png\r\n";
        let cyc_b = b"cyc_a.dref\r\nd2.png\r\n";
        let files: [(&str, &[u8], bool); 7] = [
            ("base.png", &base_png, false),
            ("d1.png", &d1_png, false),
            ("d2.png", &d2_png, false),
            ("step1.dref", dref1, false),
            ("step2.dref", dref2, false),
            ("cyc_a.dref", cyc_a, false),
            ("cyc_b.dref", cyc_b, false),
        ];
        crate::xp3::tests::create(&files, &crate::keys::Scheme::Plain, &dir.0.join("data.xp3"));
        let g = Game::open(Some(dir.0.clone()), None).unwrap();
        let c = Cache::default();
        let (a, i) = g.find("step2.dref").unwrap();
        let p = plan(&g, &c, a, i).unwrap().unwrap();
        assert_eq!(p.parts.len(), 3);
        let img = render(&g, &c, &p).unwrap();
        assert_eq!((&img.rgba[0..4], &img.rgba[4..8], &img.rgba[8..12]), (&[10, 20, 30, 255][..], &[200, 0, 0, 255][..], &[0, 200, 0, 255][..]));
        // 循环 .dref 必须报错，不能无限递归。
        let (ca, ci) = g.find("cyc_a.dref").unwrap();
        assert!(plan(&g, &c, ca, ci).is_err());
    }

    #[test]
    fn find_image_prefers_higher_mount_rank_across_extensions() {
        let dir = crate::samples::TempDir::new("compose-rank");
        let base_png = crate::images::to_png(&Image { width: 1, height: 1, rgba: vec![1, 2, 3, 255] }).unwrap();
        let patch_bmp = crate::images::to_png(&Image { width: 1, height: 1, rgba: vec![9, 8, 7, 255] }).unwrap();
        let startup = b"Storages.addAutoPath(\"fgimage/\");\nStorages.addAutoPath(\"adult.xp3>\");\n";
        crate::xp3::tests::create(
            &[("startup.tjs", startup, false), ("fgimage/hero_01.png", &base_png, false)],
            &crate::keys::Scheme::Plain,
            &dir.0.join("data.xp3"),
        );
        crate::xp3::tests::create(&[("hero_01.tlg", &patch_bmp, false)], &crate::keys::Scheme::Plain, &dir.0.join("adult.xp3"));
        let g = Game::open(Some(dir.0.clone()), None).unwrap();
        let (a, i) = find_image(&g, "hero_01").unwrap().unwrap();
        assert_eq!(g.archives[a].name(), "adult.xp3");
        assert_eq!(g.archives[a].entries[i].name, "hero_01.tlg");
    }
}

#[cfg(test)]
mod dpak_samples {
    /// MD5（RFC 1321），只给样本核对用。
    pub fn md5(input: &[u8]) -> [u8; 16] {
        let s: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23,
            4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
        let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
        let mut msg = input.to_vec();
        let bits = (input.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend(bits.to_le_bytes());
        for chunk in msg.chunks(64) {
            let m: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
            let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
            for i in 0..64 {
                let (f, g) = match i / 16 {
                    0 => ((b & c) | (!b & d), i),
                    1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    2 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
                a = d;
                d = c;
                c = b;
                b = b.wrapping_add(f.rotate_left(s[i]));
            }
            a0 = a0.wrapping_add(a);
            b0 = b0.wrapping_add(b);
            c0 = c0.wrapping_add(c);
            d0 = d0.wrapping_add(d);
        }
        let mut out = [0u8; 16];
        for (i, v) in [a0, b0, c0, d0].iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// 样本（`VNAB_KRKR_DPAK` 写游戏，相对样本目录）：`.dpak` 的十六进制键不是图的内容（文件字节、解出的像素）的 MD5，
    /// 是 `.dref` 照写的名字；每个被 `.dref` 引用的资源都有标签。
    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES + VNAB_KRKR_DPAK）"]
    fn dpak_keys_are_names() {
        assert_eq!(crate::io::hex(&md5(b"abc")).to_lowercase(), "900150983cd24fb0d6963f7d28e17f72");
        let game = std::env::var("VNAB_KRKR_DPAK").expect("样本测试需要环境变量 VNAB_KRKR_DPAK 指向含 .dpak 的游戏子目录");
        let work = crate::samples::TempDir::new("dpak-work");
        let g = crate::game::Game::open(Some(crate::samples::root().join(game)), Some(work.0.clone())).unwrap();
        let (mut n, mut hex, mut md5_hits, mut labelled) = (0, 0, 0, 0);
        for (a, arc) in g.archives.iter().enumerate() {
            for (i, e) in arc.entries.iter().enumerate().filter(|(_, e)| e.name.ends_with(".dpak")) {
                let p = crate::psb::Psb::parse(&arc.read(i).unwrap()).unwrap();
                for (k, v) in p.root.dict().unwrap_or_default() {
                    let Some(b) = p.resource(v) else { continue };
                    n += 1;
                    let stem = k.rsplit_once('.').map_or(k.as_str(), |x| x.0).to_lowercase();
                    if stem.len() != 32 || !stem.bytes().all(|c| c.is_ascii_hexdigit()) {
                        continue;
                    }
                    hex += 1;
                    let pixels = crate::images::decode(b).map(|im| crate::io::hex(&md5(&im.rgba)).to_lowercase()).unwrap_or_default();
                    md5_hits += usize::from(crate::io::hex(&md5(b)).to_lowercase() == stem || pixels == stem);
                    let part =
                        super::Part { name: k.clone(), left: 0, top: 0, size: (0, 0), opacity: 255, blend: 0, place: super::Place::Resource(a, i, k.clone()) };
                    if let Some((label, _)) = super::dpak_label(&g, &part).unwrap() {
                        labelled += 1;
                        if labelled <= 3 {
                            println!("{} : {k} → {label}", e.name);
                        }
                    }
                }
            }
        }
        println!("资源 {n}，十六进制键 {hex}，其中是内容 / 像素 MD5 的 {md5_hits}，有 .dref 标签的 {labelled}");
        assert_eq!(md5_hits, 0);
        assert!(labelled > 0);
        std::fs::remove_dir_all(&work.0).ok();
    }
}
