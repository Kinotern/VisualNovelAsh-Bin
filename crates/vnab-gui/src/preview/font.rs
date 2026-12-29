//! 字体预览（“阅读”页）：用字体本身渲染示例语句（多个字号）、可编辑的自定义示例、常用字符表、Unicode 区块覆盖、
//! name 表、cmap 子表、可变字体轴、表目录；属性（家族名、版本、字重……）放进预览的属性区。
//!
//! - 按内容头认（[`vnab_media::font::sniff`]），原始字体不看扩展名；UE 的 .ufont 另校验封装长度：引擎给的是二进制（十六进制）预览时，宿主
//!   看字节是不是字体。读在解码线程里做（[`analyze`]），坏的字体是错误（阅读页写原因，控制台记一行）。
//! - 字体从内存交给 GPUI 的文字系统（DirectWrite 的内存字体），不安装到系统、不写临时文件。交过去的是这个字体
//!   自己的表、name 表换成独一无二的家族名（[`vnab_media::font::Face::display_font`]），所以不会和系统里同名的
//!   字体、集合里别的字体混在一起；交过去后核对文字系统里确实有这个家族，没有就报错，不拿别的字体代替。
//! - 字体里没有的字（cmap 没有映射到字形）不交给文字系统（交过去它会用后备字体画出来），画成缺字标记，
//!   并在下面列出来。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gpui::{prelude::*, *};
use vnab_core::browse::{Body, Content, prop, prop_hint};
use vnab_core::log::{Cat, Line, count};
use vnab_media::font::{self, BLOCKS, Container, Face, FontFile, Outline, Wrapper};

use super::{Preview, tip};
use crate::app::Browser;
use crate::input::{InputEvent, TextInput};
use crate::theme::*;

/// 在后台解码线程预构建的第 0 个字体的显示字节、静态分析表、深层元数据与属性行，
/// 避免打开字体预览时在 UI 线程执行 SFNT 序列化与码位覆盖扫描。
pub struct PrebuiltFace {
    pub family: String,
    /// 首次注册进文字系统时直接移出（零拷贝）；若需按新语言重试再按需重建。
    pub display_bytes: Mutex<Option<Vec<u8>>>,
    pub tables: CachedTables,
    pub inspect: vnab_core::inspect::InspectReport,
    pub props: Vec<String>,
    pub info: String,
    /// 预构建时的界面语言（`vnab_core::i18n::zh()`），切换语言时自动重建文本表。
    pub zh: bool,
}

/// 后台解码线程产出的字体文件及预构建的首字体数据。
pub struct AnalyzedFont {
    pub file: FontFile,
    pub face0: Option<PrebuiltFace>,
}

impl AnalyzedFont {
    /// 解析完 `FontFile` 后在后台线程同步预构建 face 0 的显示字体字节与覆盖率/检查表。
    #[must_use]
    pub fn from_file(file: FontFile) -> Self {
        let face0 = file.faces.first().map(|face| prebuild_face(&file, face, 0));
        Self { file, face0 }
    }
}

/// 读字体的结果（解码线程里做，和预览一起缓存）。
pub type Analysis = Result<AnalyzedFont, String>;

/// 示例语句（两行，固定）。
pub const SAMPLE: [&str; 2] = ["吾辈是猫，生于荒野。", "无名无姓，亦无所求。"];
/// 示例的字号（px）。
pub const SIZES: [f32; 6] = [12., 18., 24., 36., 48., 72.];

/// 常用汉字（现代汉语里最常用的字，按字频）。
const COMMON_HANZI: &str = "的一是不了在人有我他这个们中来上大为和国地到以说时要就出会可也你对生能而子那得于着下自之年过发后作里用道行所然家种事成方多经么去法学如都同现当没动面起看定天分还进好小部其些主样理心她本前开但因只从想实日军者意无力它与长把机十民第公此已工使情明性知全三又关点正业外将两高间由问很最重并物手应战向头文体政美相见被利什二等产或新己制身果加西斯月话合回特代内信表化老给世位次度门任常先海通教儿原东声提立及比员解水名真论处走义各入几口认条平系气题活尔更别打女变四神总何电数安少报才结反受目太量再感建务做接必场件计管期市直德资命山金指克许统区保至队形社便空决治展马科司五基眼书非则听白却界达光放强即像难且权思王象完设式色路记南品住告类求据程北边死张该交规万取拉格望觉术领共确传师观清今切院让识候带导争运笑飞风步改收根干造言联持组每济车亲极林服快办议往元英士证近失转夫令准布始怎呢存未远叫台单影具罗字爱击流备兵连调深商算质团集百需价花党华城石级整府离况亚请技际约示复病息究线似官火断精满支视消越器容照须九增研写称企八功吗包片史委乎查轻易早曾除农找装广显吧阿李标谈吃图念六引历首医局突专费号尽另周较注语仅考落青随选列武红响虽推势参希古众构房半节土投某案黑维革划敌致陈律足态护七兴派孩验责营星够章音跟志底站严巴例防族供效续施留讲型料终答紧黄绝奇察母京段依批群项故按河米围江织害斗双境客纪采举杀攻父苏密低朝友诉止细愿千值仍男钱破网热助倒育属坐帝限船脸职速刻乐否刚威毛状率甚独球般普怕弹校苦创假久错承印晚兰试股拿脑预谁益阳若哪微尼继送急血惊伤素药适波夜省初喜卫源食险待述陆习置居劳财环排福纳欢雷警获模充负云停木游龙树疑层冷洲冲射略范竟句室异激汉村哈策演简卡罪判担州静退既衣您宗积余痛检差富灵协角占配征修皮挥胜降阶审沉坚善妈刘读啊超免压银买皇养伊怀执副乱抗犯追帮宣佛岁航优怪香著田铁控税左右份穿艺背阵草脚概恶块顿敢守酒岛托央户烈洋哥索胡款靠评版宝座释景顾弟登货互付伯慢欧换闻危忙核暗姐介坏讨丽良序升监临亮露永呼味野架域沙掉括舰鱼杂误湖钟奔牙伙闹妹聊粮鲁罢剧绍迹瓦";
/// 字形对照：(简体, 日文, 繁体)。
const VARIANTS: [(char, char, char); 20] = [
    ('辈', '輩', '輩'),
    ('国', '国', '國'),
    ('说', '説', '說'),
    ('这', '這', '這'),
    ('门', '門', '門'),
    ('东', '東', '東'),
    ('发', '発', '發'),
    ('气', '気', '氣'),
    ('学', '学', '學'),
    ('对', '対', '對'),
    ('时', '時', '時'),
    ('书', '書', '書'),
    ('语', '語', '語'),
    ('猫', '猫', '貓'),
    ('广', '広', '廣'),
    ('图', '図', '圖'),
    ('经', '経', '經'),
    ('读', '読', '讀'),
    ('战', '戦', '戰'),
    ('实', '実', '實'),
];

/// 引擎给的是二进制预览（文字的十六进制 / 只有信息）且字节是字体时读它；别的给 None。
#[must_use]
pub fn analyze(content: &Content) -> Option<Arc<Analysis>> {
    if !matches!(content.body, Body::Text { .. } | Body::Info(_)) || content.edit.is_some() {
        return None;
    }
    let bytes = font::preview_bytes(&content.name, &content.bytes)?;
    Some(Arc::new(font::read(bytes).map(AnalyzedFont::from_file).map_err(|e| format!("{e:#}"))))
}

/// 字符网格每行字符数（用于 `scrollbar::list` 按行虚拟化常用汉字表）。
const CHAR_ROW_COLS: usize = 16;

/// 缓存某个字体的静态分析表行，避免每帧重复计算 `font::coverage` 与表字符串。
#[derive(Clone, Default)]
pub struct CachedTables {
    pub blocks: Vec<Vec<(String, bool)>>,
    pub names: Vec<Vec<(String, bool)>>,
    pub cmaps: Vec<Vec<(String, bool)>>,
    pub axes: Vec<Vec<(String, bool)>>,
    pub tables: Vec<Vec<(String, bool)>>,
    pub hanzi_have: usize,
    pub hanzi_rows: Vec<Vec<char>>,
}

/// 预览里的字体页状态。
pub struct FontView {
    pub file: Arc<Analysis>,
    /// 显示 TTC 里的第几个字体。
    pub face: usize,
    pub custom: Entity<TextInput>,
    pub scroll: ScrollHandle,
    pub hanzi_scroll: UniformListScrollHandle,
    pub cached: CachedTables,
    /// 引擎给的信息行、属性（换字体时在它们后面接这个字体的属性）。
    base_info: String,
    base_notes: Vec<String>,
    /// `vnab_media::font::inspect_face` 生成的深层结构化元数据（OS/2 代码页、PANOSE、OpenType 特性、WOFF/WOFF2 等）。
    pub inspect: Option<vnab_core::inspect::InspectReport>,
}

/// 清除失败的字体注册缓存（切换界面语言时调用，使报错按新语言重新生成）。
pub fn clear_failed_reg() {
    REG.with_borrow_mut(|m| m.retain(|_, v| v.is_ok()));
}

/// 切换语言时刷新字体页占位符与缓存表。
pub fn refresh_language(p: &mut Preview, cx: &mut App) {
    let face = if let Some(v) = &p.font {
        v.custom.update(cx, |t, cx| t.set_placeholder(tr!("输入要用这个字体显示的文字", "Type text to show in this font"), cx));
        Some(v.face)
    } else {
        None
    };
    if let Some(i) = face {
        set_face(p, i, cx);
    }
}

fn family_name(hash: u64, face_index: u32) -> String {
    format!("vnab font {:016x} {}", hash, face_index)
}

fn prebuild_face(file: &FontFile, face: &Face, index: usize) -> PrebuiltFace {
    let family = family_name(file.hash, face.index);
    let display_bytes = face.display_font(&file.data, &family);
    let cov = font::coverage(&face.chars);
    let tables = build_tables_with(face, &cov);
    let inspect = font::inspect_face(file, index);
    let props = props_with(file, face, &cov);
    let info = info_line(file, face);
    PrebuiltFace { family, display_bytes: Mutex::new(Some(display_bytes)), tables, inspect, props, info, zh: vnab_core::i18n::zh() }
}

fn build_tables_with(face: &Face, coverage: &[(Option<usize>, usize)]) -> CachedTables {
    let blocks = coverage
        .iter()
        .map(|&(b, n)| match b.and_then(|i| BLOCKS.get(i)) {
            Some(&(a, z, zh, en)) => {
                vec![(tr!(zh, en).to_owned(), false), (format!("U+{a:04X}–U+{z:04X}"), false), (format!("{} / {}", count(n), count(z - a + 1)), false)]
            }
            None => vec![(tr!("其他区块", "Other blocks").to_owned(), false), (String::new(), false), (count(n), false)],
        })
        .collect();
    let names = face
        .names
        .iter()
        .map(|n| {
            vec![
                (format!("{} {}", n.id, font::name_id_label(n.id)), false),
                (format!("{} / {}", font::platform_name(n.platform), n.encoding), false),
                (n.lang.clone(), false),
                (
                    n.value.clone().unwrap_or_else(|| trf!("未知编码或无法解码，{} 字节", "Unknown encoding or not decodable, {} bytes", n.raw)),
                    n.value.is_none(),
                ),
            ]
        })
        .collect();
    let cmaps = face
        .cmaps
        .iter()
        .map(|c| {
            vec![
                (font::platform_name(c.platform), false),
                (c.encoding.to_string(), false),
                (c.format.to_string(), false),
                (if c.format == 14 { tr!("异体字序列", "variation sequences").to_owned() } else { count(c.count) }, false),
            ]
        })
        .collect();
    let axes = face
        .axes
        .iter()
        .map(|a| {
            let name = face.display_name(a.name_id).unwrap_or_default();
            vec![
                (a.tag.clone(), false),
                (name, false),
                (a.min.to_string(), false),
                (a.default.to_string(), false),
                (a.max.to_string(), false),
                (if a.hidden { tr!("隐藏", "hidden") } else { "" }.to_owned(), false),
            ]
        })
        .collect();
    let tables = face
        .tables
        .iter()
        .map(|t| {
            let ok = t.checksum == t.computed;
            vec![
                (t.tag.clone(), false),
                (format!("0x{:08X}", t.offset), false),
                (vnab_core::log::size(u64::from(t.length)), false),
                (format!("{:08X}", t.checksum), false),
                (
                    if ok {
                        tr!("一致", "verified").to_owned()
                    } else {
                        trf!("不一致，按内容是 {:08X}", "does not match, content gives {:08X}", t.computed)
                    },
                    !ok,
                ),
            ]
        })
        .collect();
    let hanzi: Vec<char> = COMMON_HANZI.chars().collect();
    let hanzi_have = hanzi.iter().filter(|c| face.has(**c)).count();
    let hanzi_rows = hanzi.chunks(CHAR_ROW_COLS).map(<[char]>::to_vec).collect();
    CachedTables { blocks, names, cmaps, axes, tables, hanzi_have, hanzi_rows }
}

/// 注册进文字系统的字体：家族名和这个字体自己的字重、样式（按它们选，不会合成粗体 / 斜体）。
#[derive(Clone)]
struct Reg {
    family: SharedString,
    weight: FontWeight,
    style: FontStyle,
}

thread_local! {
    /// (内容哈希, 集合里的下标) → 注册结果。GPUI 的文字系统不能移除字体，同一个字体只交一次。
    static REG: RefCell<HashMap<(u64, u32), Result<Reg, String>>> = RefCell::new(HashMap::new());
    /// 自定义示例的文字（换文件时留着）。
    static CUSTOM: RefCell<String> = const { RefCell::new(String::new()) };
}

fn register(file: &FontFile, face: &Face, prebuilt: Option<&PrebuiltFace>, cx: &mut App) -> Result<Reg, String> {
    let key = (file.hash, face.index);
    if let Some(r) = REG.with_borrow(|m| m.get(&key).cloned()) {
        return r;
    }
    let (family, bytes) = match prebuilt.and_then(|pb| pb.display_bytes.lock().ok().and_then(|mut g| g.take()).map(|b| (pb.family.clone(), b))) {
        Some((fam, data)) => (fam, data),
        None => {
            let fam = family_name(file.hash, face.index);
            let data = face.display_font(&file.data, &fam);
            (fam, data)
        }
    };
    let r = cx
        .text_system()
        .add_fonts(vec![Cow::Owned(bytes)])
        .map_err(|e| trf!("文字系统不接受这个字体：{e:#}", "The text system does not accept this font: {e:#}"))
        .and_then(|()| {
            if cx.text_system().all_font_names().contains(&family) {
                Ok(())
            } else {
                Err(tr!(
                    "文字系统（DirectWrite）里没有出现这个字体，不能用它显示",
                    "The font does not appear in the text system (DirectWrite); it cannot be shown"
                )
                .to_owned())
            }
        })
        .map(|()| {
            let (weight, sel) = face.os2.as_ref().map_or((400, 0), |o| (o.weight, o.fs_selection));
            let style = if sel & 0x0200 != 0 {
                FontStyle::Oblique
            } else if sel & 1 != 0 || face.head.mac_style & 2 != 0 {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
            Reg { family: family.into(), weight: FontWeight(f32::from(weight)), style }
        });
    REG.with_borrow_mut(|m| m.insert(key, r.clone()));
    r
}

/// 新的预览是字体时：建字体页，换上字体的信息行和属性。坏的字体返回控制台要记的错误。
pub fn attach(p: &mut Preview, a: Arc<Analysis>, cx: &mut Context<Browser>) -> Option<Line> {
    let custom = cx.new(|cx| {
        let mut t = TextInput::new(tr!("输入要用这个字体显示的文字", "Type text to show in this font"), cx);
        t.set_text(CUSTOM.with_borrow(Clone::clone), cx);
        t
    });
    cx.subscribe(&custom, |this, inp, ev: &InputEvent, cx| match ev {
        InputEvent::Changed(t) => {
            CUSTOM.with_borrow_mut(|c| t.clone_into(c));
            cx.notify();
        }
        InputEvent::Dismissed => {
            cx.notify();
        }
        InputEvent::Submitted(_) => {}
        InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
    })
    .detach();
    let err =
        a.as_ref().as_ref().err().map(|e| Line::error(Cat::Preview, trf!("无法读取字体：{e}", "Cannot read the font: {e}")).value(p.content.name.clone()));
    p.font = Some(FontView {
        file: a,
        face: 0,
        custom,
        scroll: ScrollHandle::new(),
        hanzi_scroll: UniformListScrollHandle::new(),
        cached: CachedTables::default(),
        base_info: p.content.info.clone(),
        base_notes: p.content.notes.clone(),
        inspect: None,
    });
    set_face(p, 0, cx);
    err
}

/// 换到集合里的第 `i` 个字体：注册它，信息行和属性换成它的，并重建缓存表。
pub fn set_face(p: &mut Preview, i: usize, cx: &mut App) {
    let Some(v) = &mut p.font else { return };
    let Ok(analyzed) = v.file.as_ref() else { return };
    let file = &analyzed.file;
    let Some(face) = file.faces.get(i) else { return };
    v.face = i;
    v.scroll.set_offset(point(px(0.), px(0.)));
    let prebuilt = if i == 0 { analyzed.face0.as_ref() } else { None };
    let _ = register(file, face, prebuilt, cx);
    let zh_now = vnab_core::i18n::zh();
    let (cached, rep, extra_props, info) = match prebuilt.filter(|pb| pb.zh == zh_now) {
        Some(pb) => (pb.tables.clone(), pb.inspect.clone(), pb.props.clone(), pb.info.clone()),
        None => {
            let cov = font::coverage(&face.chars);
            (build_tables_with(face, &cov), font::inspect_face(file, i), props_with(file, face, &cov), info_line(file, face))
        }
    };
    v.cached = cached;
    v.inspect = (!rep.is_empty()).then_some(rep.clone());
    let mut notes = v.base_notes.clone();
    notes.push(prop(tr!("引擎信息行", "Engine info line"), &v.base_info));
    notes.extend(extra_props);
    let c = &p.content;
    p.content = Arc::new(Content { info, notes, inspect: (!rep.is_empty()).then(|| Box::new(rep)), ..(**c).clone() });
}

fn format_name(file: &FontFile) -> String {
    let sfnt = |v: [u8; 4]| if &v == b"OTTO" { "OpenType" } else { "TrueType" };
    match (&file.wrapper, file.container) {
        (Some(Wrapper::Woff(h)), _) => format!("WOFF {}.{} · {}", h.major, h.minor, sfnt(h.flavor)),
        (Some(Wrapper::Woff2(h)), _) if &h.flavor == b"ttcf" => format!("WOFF2 {}.{} · TTC", h.major, h.minor),
        (Some(Wrapper::Woff2(h)), _) => format!("WOFF2 {}.{} · {}", h.major, h.minor, sfnt(h.flavor)),
        (None, Container::Collection) => "TTC".to_owned(),
        (None, _) => sfnt(file.faces.first().map_or([0; 4], |f| f.dir.version)).to_owned(),
    }
}

fn outline_name(face: &Face) -> String {
    match face.outline {
        Outline::TrueType => tr!("TrueType 轮廓（glyf）", "TrueType outlines (glyf)").to_owned(),
        Outline::Cff => tr!("CFF 轮廓", "CFF outlines").to_owned(),
        Outline::Cff2 => tr!("CFF2 轮廓", "CFF2 outlines").to_owned(),
        Outline::Other if face.other_outlines.is_empty() => tr!("没有轮廓", "No outlines").to_owned(),
        Outline::Other => face.other_outlines.join(tr!("，", ", ")),
    }
}

/// 信息行：格式 · 大小 · 字体数 / 字形数。
fn info_line(file: &FontFile, face: &Face) -> String {
    let mut extra = Vec::new();
    if file.faces.len() > 1 {
        extra.push(vnab_core::log::items(file.faces.len(), "个字体", "fonts"));
    }
    extra.push(vnab_core::log::items(usize::from(face.glyphs), "个字形", "glyphs"));
    vnab_core::browse::info_line(&format_name(file), "", "", "", Some(file.file_size as u64), &extra)
}

fn tag4(v: [u8; 4]) -> String {
    font::sfnt::tag_text(v)
}

/// 名字的各语言写成属性：一种文字一行，值后面接 ` — 语言`。
fn name_props(out: &mut Vec<String>, face: &Face, id: u16) {
    for (v, langs) in face.name(id) {
        out.push(prop(&font::name_id_label(id), format!("{v} — {}", langs.join(tr!("，", ", ")))));
    }
}

/// 属性区的项（标签、值；长的说明在悬停里）。
fn props_with(file: &FontFile, face: &Face, blocks: &[(Option<usize>, usize)]) -> Vec<String> {
    let mut out = Vec::new();
    out.push(prop(tr!("字体格式", "Font format"), format_name(file)));
    if let Some(c) = &file.collection {
        out.push(prop(
            tr!("集合", "Collection"),
            trf!(
                "TTC {}.{}，{}，当前第 {} 个",
                "TTC {}.{}, {}, showing font {}",
                c.major,
                c.minor,
                vnab_core::log::items(c.offsets.len(), "个字体", "fonts"),
                face.index + 1
            ),
        ));
    }
    match &file.wrapper {
        Some(Wrapper::Woff(h)) => {
            out.push(prop(
                tr!("压缩", "Compression"),
                trf!(
                    "zlib（每张表），{} → {}",
                    "zlib per table, {} → {}",
                    vnab_core::log::size(u64::from(h.length)),
                    vnab_core::log::size(u64::from(h.total_sfnt_size))
                ),
            ));
            if let Some((c, o)) = h.meta {
                out.push(prop(
                    tr!("扩展元数据", "Extended metadata"),
                    format!("{} → {}", vnab_core::log::size(u64::from(c)), vnab_core::log::size(u64::from(o))),
                ));
            }
            if let Some(n) = h.private {
                out.push(prop(tr!("私有数据", "Private data"), vnab_core::log::size(u64::from(n))));
            }
        }
        Some(Wrapper::Woff2(h)) => {
            let t: Vec<String> = h.tables.iter().filter(|e| e.transformed()).map(|e| tag4(e.tag).trim_end().to_owned()).collect();
            let v = trf!(
                "Brotli，{} → {}",
                "Brotli, {} → {}",
                vnab_core::log::size(u64::from(h.total_compressed_size)),
                vnab_core::log::size(u64::from(h.total_sfnt_size))
            );
            out.push(prop(tr!("压缩", "Compression"), v));
            out.push(prop(tr!("变换的表", "Transformed tables"), if t.is_empty() { tr!("无", "None").to_owned() } else { t.join(tr!("，", ", ")) }));
            if let Some((c, o)) = h.meta {
                out.push(prop(
                    tr!("扩展元数据", "Extended metadata"),
                    format!("{} → {}", vnab_core::log::size(u64::from(c)), vnab_core::log::size(u64::from(o))),
                ));
            }
            if let Some(n) = h.private {
                out.push(prop(tr!("私有数据", "Private data"), vnab_core::log::size(u64::from(n))));
            }
        }
        None => {}
    }
    for id in [1, 2, 16, 17, 4, 6, 5] {
        name_props(&mut out, face, id);
    }
    out.push(prop(tr!("字体修订版本", "Font revision"), format!("{:.3}", face.head.revision)));
    for id in [0, 7, 8, 9, 11, 13, 14] {
        name_props(&mut out, face, id);
    }
    if let Some(o) = &face.os2 {
        let vendor = o.vendor.iter().all(|c| (0x20..0x7F).contains(c)).then(|| o.vendor.iter().map(|&c| char::from(c)).collect::<String>());
        out.push(prop(tr!("厂商 ID", "Vendor ID"), vendor.map_or_else(|| format!("0x{:08X}", u32::from_be_bytes(o.vendor)), |v| v.trim_end().to_owned())));
        let w = font::weight_name(o.weight);
        out.push(prop(tr!("字重", "Weight"), if w.is_empty() { o.weight.to_string() } else { format!("{} — {w}", o.weight) }));
        out.push(prop(tr!("字宽", "Width"), font::width_name(o.width).map_or_else(|| o.width.to_string(), |(n, pct)| format!("{} — {n}，{pct}", o.width))));
    }
    out.push(prop(tr!("斜体", "Italic"), italic(face)));
    out.push(prop("unitsPerEm", face.head.units_per_em));
    out.push(prop_hint(
        tr!("上升 / 下降 / 行距", "Ascender / descender / line gap"),
        format!("{} / {} / {}", face.hhea.ascender, face.hhea.descender, face.hhea.line_gap),
        tr!("hhea 表的 ascender、descender、lineGap（字体单位）", "ascender, descender, lineGap of the hhea table (font units)"),
    ));
    if let Some(o) = &face.os2 {
        out.push(prop_hint(
            tr!("OS/2 印刷度量", "OS/2 typo metrics"),
            format!("{} / {} / {}", o.typo.0, o.typo.1, o.typo.2),
            tr!("OS/2 表的 sTypoAscender、sTypoDescender、sTypoLineGap", "sTypoAscender, sTypoDescender, sTypoLineGap of the OS/2 table"),
        ));
        out.push(prop_hint(
            tr!("OS/2 Windows 度量", "OS/2 Windows metrics"),
            format!("{} / {}", o.win.0, o.win.1),
            tr!("OS/2 表的 usWinAscent、usWinDescent", "usWinAscent, usWinDescent of the OS/2 table"),
        ));
    }
    out.push(prop(tr!("字形数", "Glyphs"), count(face.glyphs)));
    out.push(prop(tr!("轮廓", "Outlines"), outline_name(face)));
    let subs: Vec<String> = face.cmaps.iter().map(|c| trf!("({}, {}) 格式 {}", "({}, {}) format {}", c.platform, c.encoding, c.format)).collect();
    out.push(prop_hint(
        tr!("字符映射", "Character map"),
        if subs.is_empty() { tr!("没有 cmap 表", "No cmap table").to_owned() } else { subs.join(tr!("，", ", ")) },
        tr!("cmap 子表：(平台 ID, 编码 ID) 和子表格式", "cmap subtables: (platform ID, encoding ID) and subtable format"),
    ));
    out.push(prop(
        tr!("覆盖码位", "Code points"),
        trf!("{} 个，{} 个 Unicode 区块", "{}, in {} Unicode blocks", count(face.chars.len()), blocks.iter().filter(|(b, _)| b.is_some()).count()),
    ));
    if face.axes.is_empty() {
        out.push(prop(tr!("可变字体轴", "Variation axes"), tr!("无", "None")));
    } else {
        let axes: Vec<String> = face.axes.iter().map(|a| format!("{} {}–{} ({})", a.tag.trim_end(), a.min, a.max, a.default)).collect();
        out.push(prop_hint(
            tr!("可变字体轴", "Variation axes"),
            trf!("{}，{} 个命名实例", "{}, {} named instances", axes.join(tr!("，", ", ")), face.instances),
            tr!("fvar 表：轴标签 最小–最大（默认）", "fvar table: axis tag min–max (default)"),
        ));
    }
    if let Some(o) = &face.os2 {
        out.push(prop_hint(
            tr!("嵌入许可", "Embedding permissions"),
            font::fs_type_text(o.fs_type),
            tr!(
                "OS/2 表的 fsType：字体能不能嵌入文档、嵌入后能做什么",
                "fsType of the OS/2 table: whether the font may be embedded in documents and what may be done with it"
            ),
        ));
    }
    out.push(prop(tr!("创建日期", "Created"), font::date(face.head.created)));
    out.push(prop(tr!("修改日期", "Modified"), font::date(face.head.modified)));
    let bad = face.tables.iter().filter(|t| t.checksum != t.computed).count();
    let tables = if bad == 0 {
        trf!("{} 张表，校验和全部一致", "{} tables, all checksums verified", face.tables.len())
    } else {
        trf!("{} 张表，{} 张校验和不一致", "{} tables, {} checksums do not match", face.tables.len(), bad)
    };
    out.push(prop(tr!("表目录", "Table directory"), tables));
    if let Some(ok) = face.whole_checksum {
        out.push(prop_hint(
            "checkSumAdjustment",
            if ok {
                trf!("0x{:08X}，一致", "0x{:08X}, verified", face.head.checksum_adjustment)
            } else {
                trf!("0x{:08X}，不一致", "0x{:08X}, does not match", face.head.checksum_adjustment)
            },
            tr!(
                "head 表记的整个文件的校验值（0xB1B0AFBA 减去整个文件的校验和）",
                "The whole-file check value in head (0xB1B0AFBA minus the checksum of the whole file)"
            ),
        ));
    }
    out
}

fn italic(face: &Face) -> String {
    let sel = face.os2.as_ref().map_or(0, |o| o.fs_selection);
    let mut parts = Vec::new();
    if sel & 1 != 0 {
        parts.push("ITALIC");
    }
    if sel & 0x0200 != 0 {
        parts.push("OBLIQUE");
    }
    let angle = face.post.as_ref().map_or(0.0, |p| p.italic_angle);
    match (parts.is_empty(), angle == 0.0) {
        (true, true) => tr!("否", "No").to_owned(),
        (true, false) => trf!("否，倾斜角 {angle}°", "No, italic angle {angle}°"),
        (false, _) => trf!("是 — fsSelection {}，倾斜角 {angle}°", "Yes — fsSelection {}, italic angle {angle}°", parts.join(" | ")),
    }
}

// ---------------------------------------------------------------------- 视图渲染

fn section(title: impl Into<SharedString>, note: Option<String>) -> Div {
    let head =
        div().flex().items_baseline().gap_2().child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(text())).child(title.into()));
    let head = match note {
        Some(n) => head.child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(n)),
        None => head,
    };
    div().flex().flex_col().gap_2().child(head)
}

/// 用这个字体写一段文字：有字形的交给文字系统，没有的画成缺字标记。
fn run(id: impl Into<SharedString>, s: &str, face: &Face, reg: &Reg, size: f32) -> Stateful<Div> {
    let id = id.into();
    let mut row = div().id(id.clone()).flex().flex_wrap().items_center().min_h(px(size * 1.3));
    let mut buf = String::new();
    // 不给后备字体：有字形的才交过来。
    let f = Font { family: reg.family.clone(), features: FontFeatures::default(), fallbacks: None, weight: reg.weight, style: reg.style };
    let styled = |s: String| div().font(f.clone()).text_size(px(size)).line_height(px(size * 1.3)).text_color(rgb(text())).child(s);
    for (i, c) in s.chars().enumerate() {
        if c.is_control() {
            continue;
        }
        if face.has(c) {
            buf.push(c);
            continue;
        }
        if !buf.is_empty() {
            row = row.child(styled(std::mem::take(&mut buf)));
        }
        row = row.child(missing_mark(SharedString::from(format!("{id}-m{i}")), c, size));
    }
    if !buf.is_empty() {
        row = row.child(styled(buf));
    }
    row
}

/// 缺字标记：虚线框，框里用界面字体小字写出是哪个字（标明不是这个字体画的），悬停写码位。
fn missing_mark(id: SharedString, c: char, size: f32) -> Stateful<Div> {
    let s = size.max(12.);
    div()
        .id(id)
        .flex_none()
        .w(px(s * 0.9))
        .h(px(s))
        .mx(px(1.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_dashed()
        .border_color(rgb(danger()))
        .rounded(px(2.))
        .text_size(px((s * 0.4).max(8.)))
        .text_color(rgb(danger()))
        .font_family(UI_FONT)
        .child(c.to_string())
        .tooltip(tip(trf!("缺字：U+{:04X} {c} — 这个字体没有它的字形", "Missing: U+{:04X} {c} — the font has no glyph for it", u32::from(c))))
}

fn chars_text(cs: &[char]) -> String {
    cs.iter().map(|c| format!("{c} U+{:04X}", u32::from(*c))).collect::<Vec<_>>().join(tr!("，", ", "))
}

/// 字符表的一组：标题写覆盖了几个，格子里有字形的用这个字体画，没有的是缺字标记。
fn grid(id: &str, title: &str, chars: &[char], face: &Face, reg: &Reg) -> Div {
    let have = chars.iter().filter(|c| face.has(**c)).count();
    let mut cells = div().flex().flex_wrap().gap(px(2.));
    for (i, &c) in chars.iter().enumerate() {
        let cid = SharedString::from(format!("{id}-{i}"));
        let hint = format!("U+{:04X} {c}", u32::from(c));
        let cell = if face.has(c) {
            div()
                .id(cid)
                .w(px(34.))
                .h(px(34.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .bg(rgb(control()))
                .child(run(SharedString::from(format!("{id}-r{i}")), &c.to_string(), face, reg, 22.))
                .tooltip(tip(hint))
        } else {
            div().id(cid).w(px(34.)).h(px(34.)).flex().items_center().justify_center().child(missing_mark(SharedString::from(format!("{id}-x{i}")), c, 26.))
        };
        cells = cells.child(cell);
    }
    let note = trf!("覆盖 {have} / {}", "covered {have} / {}", chars.len());
    let s = section(title.to_owned(), Some(note));
    if have == 0 {
        s.child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("这个字体一个也没有", "The font has none of them")))
    } else {
        s.child(cells)
    }
}

fn range(a: u32, b: u32) -> Vec<char> {
    (a..=b).filter_map(char::from_u32).collect()
}

/// 两列以上的小表：表头灰色，列宽固定。
fn table(id: &str, head: &[&str], widths: &[f32], rows: Vec<Vec<(String, bool)>>) -> Div {
    let line = |cells: Vec<(String, bool)>, header: bool| {
        let mut r = div().flex().gap_2().py(px(2.)).text_size(px(11.5));
        for (i, (c, warn)) in cells.into_iter().enumerate() {
            let w = widths.get(i).copied().unwrap_or(0.);
            let color = if header {
                tertiary()
            } else if warn {
                warning()
            } else {
                secondary()
            };
            let cell = if w > 0. { div().flex_none().w(px(w)) } else { div().flex_1().min_w_0() };
            r = r.child(cell.text_color(rgb(color)).child(c));
        }
        r
    };
    let mut t = div().id(SharedString::from(id.to_owned())).flex().flex_col();
    t = t.child(line(head.iter().map(|h| ((*h).to_owned(), false)).collect(), true).border_b_1().border_color(rgb(border())));
    for r in rows {
        t = t.child(line(r, false));
    }
    div().child(t)
}

/// 阅读页。
pub fn view(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let Some(v) = &p.font else { return div().into_any_element() };
    let file = match v.file.as_ref() {
        Ok(a) => &a.file,
        Err(e) => {
            return div().size_full().p_4().text_color(rgb(danger())).child(trf!("无法读取字体：{e}", "Cannot read the font: {e}")).into_any_element();
        }
    };
    let Some(face) = file.faces.get(v.face) else { return div().into_any_element() };
    let reg = REG.with_borrow(|m| m.get(&(file.hash, face.index)).cloned());
    let family_copy = face.display_name(16).or_else(|| face.display_name(1));
    let mut page = crate::scrollbar::area_with("font-page", &v.scroll)
        .size_full()
        .p(px(14.))
        .pr(px(crate::scrollbar::GUTTER + 4.))
        .flex()
        .flex_col()
        .gap(px(18.))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let Some(p) = &this.preview else { return };
                let model = crate::menu::registry::build_preview_font_menu(&super::menu_ctx(p), family_copy.clone());
                this.open_context_menu("font-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
            }),
        );

    if file.faces.len() > 1 {
        let mut tabs = div().flex().flex_wrap().gap_1();
        for (i, f) in file.faces.iter().enumerate() {
            let name = f.display_name(4).or_else(|| f.display_name(1)).unwrap_or_default();
            let label = format!("{} · {name}", i + 1);
            tabs = tabs.child(chip(("font-face", i), label, i == v.face).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(p) = &mut this.preview {
                    set_face(p, i, cx);
                }
                cx.notify();
            })));
        }
        page = page.child(section(tr!("集合里的字体", "Fonts in the collection"), None).child(tabs));
    }

    let reg = match reg {
        Some(Ok(r)) => r,
        Some(Err(e)) => {
            return page.child(div().text_color(rgb(danger())).child(e)).into_any_element();
        }
        None => return page.into_any_element(),
    };

    // 示例语句：各字号两行。
    let mut samples = section(tr!("示例", "Sample"), None);
    for (k, size) in SIZES.iter().enumerate() {
        let mut lines = div().flex().flex_col();
        for (j, s) in SAMPLE.iter().enumerate() {
            lines = lines.child(run(SharedString::from(format!("sample-{k}-{j}")), s, face, &reg, *size));
        }
        samples = samples.child(
            div()
                .flex()
                .items_start()
                .gap_3()
                .child(div().flex_none().w(px(44.)).pt(px(2.)).text_size(px(11.)).text_color(rgb(tertiary())).child(format!("{size} px")))
                .child(lines),
        );
    }
    let custom_text = v.custom.read(cx).text().to_owned();
    let mut miss = face.missing(&SAMPLE.concat());
    for c in face.missing(&custom_text) {
        if !miss.contains(&c) {
            miss.push(c);
        }
    }
    page = page.child(samples);

    // 自定义示例（直接放 TextInput，不再套双层边框和背景盒）。
    let mut custom = section(tr!("自定义示例", "Custom sample"), None).child(div().w_full().max_w(px(560.)).child(v.custom.clone()));
    if !custom_text.is_empty() {
        for (k, size) in [18., 36.].iter().enumerate() {
            custom = custom.child(run(SharedString::from(format!("custom-{k}")), &custom_text, face, &reg, *size));
        }
    }
    page = page.child(custom);

    // 缺字。
    let miss_el = if miss.is_empty() {
        div().text_size(px(12.)).text_color(rgb(success())).child(tr!("示例里的字这个字体都有", "The font has every character of the samples"))
    } else {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(12.))
            .child(div().text_color(rgb(danger())).child(trf!("缺 {}", "{} missing", vnab_core::log::items(miss.len(), "个字", "characters"))))
            .child(div().text_color(rgb(secondary())).child(chars_text(&miss)))
    };
    page = page.child(
        section(
            tr!("缺字", "Missing characters"),
            Some(tr!("示例和自定义示例里这个字体没有字形的字", "Characters of the samples without a glyph in this font").to_owned()),
        )
        .child(miss_el),
    );

    // 常用字符表：小字符组直接排布，500+ 常用汉字走 scrollbar::list 按行虚拟化。
    let groups: Vec<(&str, Vec<char>)> = vec![
        ("ASCII", range(0x21, 0x7E)),
        (tr!("拉丁字母补充-1", "Latin-1 Supplement"), range(0xA1, 0xFF)),
        (tr!("中日韩符号和标点", "CJK Symbols and Punctuation"), range(0x3001, 0x303F)),
        (tr!("平假名", "Hiragana"), range(0x3041, 0x3096).into_iter().chain(range(0x3099, 0x309F)).collect()),
        (tr!("片假名", "Katakana"), range(0x30A0, 0x30FF)),
        (tr!("全角 ASCII", "Fullwidth ASCII"), range(0xFF01, 0xFF5E)),
        (tr!("半角片假名", "Halfwidth Katakana"), range(0xFF61, 0xFF9F)),
        (tr!("字形对照：简体", "Variants: Simplified"), VARIANTS.iter().map(|v| v.0).collect()),
        (tr!("字形对照：日文", "Variants: Japanese"), VARIANTS.iter().map(|v| v.1).collect()),
        (tr!("字形对照：繁体", "Variants: Traditional"), VARIANTS.iter().map(|v| v.2).collect()),
    ];
    let mut chars =
        section(tr!("常用字符", "Common characters"), Some(tr!("虚线框是这个字体没有的字", "Dashed boxes are characters the font lacks").to_owned()));
    for (i, (title, cs)) in groups.iter().enumerate() {
        chars = chars.child(grid(&format!("grid{i}"), title, cs, face, &reg));
    }
    // 常用汉字按 16 字一行虚拟化渲染，避免每帧创建上千节点。
    let hanzi_total = COMMON_HANZI.chars().count();
    let hanzi_rows = v.cached.hanzi_rows.len();
    let hanzi_note = trf!("覆盖 {} / {hanzi_total}", "covered {} / {hanzi_total}", v.cached.hanzi_have);
    let hanzi_sec = section(tr!("常用汉字", "Common Hanzi"), Some(hanzi_note));
    let hanzi_sec = if v.cached.hanzi_have == 0 {
        hanzi_sec.child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("这个字体一个也没有", "The font has none of them")))
    } else {
        let reg_h = reg.clone();
        let list_h = ((hanzi_rows as f32) * 36.0).min(360.0);
        let hanzi_list = crate::scrollbar::list(
            "font-hanzi-grid",
            hanzi_rows,
            &v.hanzi_scroll,
            cx.processor(move |this, range: std::ops::Range<usize>, _w, _cx| {
                let mut out = Vec::new();
                let Some(v) = this.preview.as_ref().and_then(|p| p.font.as_ref()) else { return out };
                let Ok(analyzed) = v.file.as_ref() else { return out };
                let Some(face) = analyzed.file.faces.get(v.face) else { return out };
                for r in range {
                    let Some(row_chars) = v.cached.hanzi_rows.get(r) else { continue };
                    let mut line = div().id(("hz-row", r)).h(px(36.)).flex().items_center().gap(px(2.));
                    for (ci, &c) in row_chars.iter().enumerate() {
                        let idx = r * CHAR_ROW_COLS + ci;
                        let cid = SharedString::from(format!("hz-{idx}"));
                        let hint = format!("U+{:04X} {c}", u32::from(c));
                        let cell = if face.has(c) {
                            div()
                                .id(cid)
                                .flex_none()
                                .w(px(34.))
                                .h(px(34.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(3.))
                                .bg(rgb(control()))
                                .child(run(SharedString::from(format!("hz-r{idx}")), &c.to_string(), face, &reg_h, 22.))
                                .tooltip(tip(hint))
                        } else {
                            div().id(cid).flex_none().w(px(34.)).h(px(34.)).flex().items_center().justify_center().child(missing_mark(
                                SharedString::from(format!("hz-x{idx}")),
                                c,
                                26.,
                            ))
                        };
                        line = line.child(cell);
                    }
                    out.push(line);
                }
                out
            }),
        )
        .h(px(list_h))
        .w_full()
        .pr(px(crate::scrollbar::GUTTER));
        hanzi_sec.child(hanzi_list)
    };
    chars = chars.child(hanzi_sec);
    page = page.child(chars);

    // Unicode 区块覆盖（使用缓存行）。
    page = page.child(section(tr!("Unicode 区块覆盖", "Unicode block coverage"), Some(trf!("{} 个码位", "{} code points", count(face.chars.len())))).child(
        table(
            "blocks",
            &[tr!("区块", "Block"), tr!("范围", "Range"), tr!("覆盖 / 区块大小", "Covered / block size")],
            &[260., 170., 0.],
            v.cached.blocks.clone(),
        ),
    ));

    // name 表。
    page = page.child(section(tr!("name 表", "name table"), Some(vnab_core::log::items(face.names.len(), "条", "records"))).child(table(
        "names",
        &[tr!("名称 ID", "Name ID"), tr!("平台 / 编码", "Platform / encoding"), tr!("语言", "Language"), tr!("值", "Value")],
        &[170., 130., 110., 0.],
        v.cached.names.clone(),
    )));

    // cmap 子表。
    page = page.child(section(tr!("字符映射（cmap）", "Character map (cmap)"), None).child(table(
        "cmaps",
        &[tr!("平台", "Platform"), tr!("编码 ID", "Encoding ID"), tr!("格式", "Format"), tr!("映射到字形的码位", "Mapped code points")],
        &[130., 90., 70., 0.],
        v.cached.cmaps.clone(),
    )));

    if !face.axes.is_empty() {
        page = page.child(
            section(tr!("可变字体轴（fvar）", "Variation axes (fvar)"), Some(trf!("{} 个命名实例", "{} named instances", face.instances))).child(table(
                "axes",
                &[tr!("标签", "Tag"), tr!("名称", "Name"), tr!("最小", "Min"), tr!("默认", "Default"), tr!("最大", "Max"), ""],
                &[60., 160., 70., 70., 70., 0.],
                v.cached.axes.clone(),
            )),
        );
    }

    // 表目录。
    let dir_note = {
        let (r, s, sh) = face.dir.expected_search();
        if (face.dir.search_range, face.dir.entry_selector, face.dir.range_shift) == (r, s, sh) {
            None
        } else {
            Some(trf!(
                "searchRange / entrySelector / rangeShift 是 {} / {} / {}，按规范应为 {r} / {s} / {sh}",
                "searchRange / entrySelector / rangeShift are {} / {} / {}, the spec gives {r} / {s} / {sh}",
                face.dir.search_range,
                face.dir.entry_selector,
                face.dir.range_shift
            ))
        }
    };
    let mut dir = section(
        tr!("表目录", "Table directory"),
        Some(trf!(
            "sfntVersion {}，偏移 0x{:X}，{} 张表",
            "sfntVersion {}, offset 0x{:X}, {} tables",
            tag4(face.dir.version),
            face.dir.offset,
            face.tables.len()
        )),
    );
    if let Some(n) = dir_note {
        dir = dir.child(div().text_size(px(11.5)).text_color(rgb(warning())).child(n));
    }
    let woff2_note = matches!(file.wrapper, Some(Wrapper::Woff2(_)) | Some(Wrapper::Woff(_)));
    if woff2_note {
        dir = dir.child(div().text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!(
            "WOFF / WOFF2 解出来的 sfnt 的表目录（偏移、校验和按重建的写法）",
            "Table directory of the sfnt decoded from WOFF / WOFF2 (offsets and checksums as rebuilt)"
        )));
    }
    page = page.child(dir.child(table(
        "tables",
        &[tr!("表", "Table"), tr!("偏移", "Offset"), tr!("大小", "Size"), tr!("校验和", "Checksum"), tr!("校验", "Check")],
        &[60., 110., 90., 90., 0.],
        v.cached.tables.clone(),
    )));

    // 右侧可折叠类 Adobe 深层元数据面板（OS/2 代码页、PANOSE、OpenType GSUB/GPOS、WOFF/WOFF2 XML 与分表压缩）。
    let dock = if this.settings.studio_dock {
        let st = crate::theme::studio();
        let width = this.settings.studio_dock_w;
        let rep = v.inspect.as_ref();
        let meta_cnt: usize = rep.map_or(0, |r| r.sections.iter().map(|s| s.rows.len()).sum());
        let mut tab = vnab_studio::DockTab::new("font-deep-meta", tr!("深层元数据", "Deep Metadata"));
        if meta_cnt > 0 {
            tab = tab.with_badge(meta_cnt.to_string());
        }
        let group = vnab_studio::DockGroup::new("font-dock", vec![tab], 0, false);
        let header = vnab_studio::render_dock_group_header(&group, st, Some(super::studio::dock_hide_button(cx)), |_, _, _| {}, None);
        let body = super::studio::render_meta_panel(this, rep, &[], &p.studio.font_dock_scroll, "font-meta-scroll", None, cx);
        vnab_studio::render_dock_shell("font-studio-dock", width, st)
            .relative()
            .child(header)
            .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
            .child(super::studio::dock_resize_handle(width, cx))
            .into_any_element()
    } else {
        super::studio::dock_collapsed_rail(tr!("元数据", "Meta"), cx)
    };

    div().size_full().flex().flex_row().child(div().flex_1().min_w_0().h_full().flex().flex_col().child(page)).child(dock).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{COMMON_HANZI, SAMPLE, analyze};
    use std::sync::Arc;
    use vnab_core::browse::{Body, Content};

    #[test]
    fn character_lists_have_no_duplicates() {
        let hanzi: Vec<char> = COMMON_HANZI.chars().collect();
        let mut seen = std::collections::HashSet::new();
        let dup: String = hanzi.iter().filter(|c| !seen.insert(**c)).collect();
        assert!(dup.is_empty(), "重复的字：{dup}");
        assert!(hanzi.iter().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(c)));
        assert!(hanzi.len() >= 500, "{}", hanzi.len());
        assert_eq!(SAMPLE.concat(), "吾辈是猫，生于荒野。无名无姓，亦无所求。");
    }

    #[test]
    fn analyze_prebuilds_face0_off_ui_thread() {
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let hmtx = vec![0x01, 0xF4, 0x00, 0x00];
        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&[0x00, 0x00, 0x50, 0x00]);
        maxp[4..6].copy_from_slice(&1u16.to_be_bytes());
        let sfnt = vnab_media::font::sfnt::write([0, 1, 0, 0], &[(*b"head", &head), (*b"hhea", &hhea), (*b"hmtx", &hmtx), (*b"maxp", &maxp)]);
        let content = Content {
            key: "test.ttf".into(),
            name: "test.ttf".into(),
            bytes: Arc::new(sfnt),
            info: String::new(),
            notes: Vec::new(),
            body: Body::Info(Vec::new()),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        let res = analyze(&content);
        assert!(res.is_some(), "expected font analysis");
        let Some(res) = res else { return };
        assert!(res.is_ok(), "expected valid analyzed font: {:?}", res.as_ref().as_ref().err());
        let Ok(analyzed) = res.as_ref() else { return };
        assert!(analyzed.face0.is_some(), "expected prebuilt face0");
        let Some(face0) = analyzed.face0.as_ref() else { return };
        assert!(face0.family.starts_with("vnab font "));
        assert!(!face0.tables.tables.is_empty());
        assert!(!face0.props.is_empty());
        assert!(!face0.info.is_empty());
        let taken = face0.display_bytes.lock().ok().and_then(|mut g| g.take());
        assert!(taken.as_ref().is_some_and(|b| !b.is_empty()));

        let mut wrapped = (content.bytes.len() as u32).to_le_bytes().to_vec();
        wrapped.extend_from_slice(&content.bytes);
        wrapped.extend_from_slice(&[0; 4]);
        let mut ue = Content { name: "face.ufont".into(), bytes: Arc::new(wrapped), ..content };
        let original_size = ue.bytes.len();
        assert!(analyze(&ue).is_some_and(|a| a.is_ok()));
        assert_eq!(ue.bytes.len(), original_size);
        Arc::make_mut(&mut ue.bytes).pop();
        assert!(analyze(&ue).is_none());
    }
}
