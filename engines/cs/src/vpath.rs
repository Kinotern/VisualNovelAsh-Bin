//! `config\startup.xml`：虚拟路径（`<INT>` 表把“类别”映射到封包、缺省扩展名和散文件目录，脚本里的资源名按它补全、查找），
//! 以及引擎从它读的别的设置（标题、画面、变量区、声音种类、存档目录）。
//!
//! ```text
//! <INT>
//!   <int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00>
//!   <int22><name>pcm_a</name><int>pcm_a.int</int><ext>ogg</ext><dir>sound\a</dir></int22>
//!   <need00>0</need00> …           必需的类别（槽位号，-1 = 没有）
//! </INT>
//! ```
//!
//! 读法照引擎（原版 cs2.exe `0x5E7C90` / `0x5E7220`；较新版可用到 `int48`）：`intNN` 最多 64 个、`needNN` 32 个、`vNN` 32 个、`groupNN` 8 个、
//! `localN` / `globalN` 各 8 个；编号超出的引擎读不到，这里报错。写了的项缺元素、数字不对都报错。
//!
//! 补全规则（KatzeSystem2 对 2.6.1.90 原入口核对过）：名字里第一个字符之后有 `/` 或 `\` 的直接用；
//! 否则最后一段没有点就加 `.扩展名`；前面加 `封包/`。例如类别 image、名字 `bg01a_111` → `image.int/bg01a_111.hg3`。
//! 引擎找资源时散文件目录（`<游戏目录>\<dir>\`）优先于封包。写法 `image:bg01a_111`（类别 + 冒号 + 名字）在命令行输入里也能用。

use anyhow::{Context, Result, bail, ensure};

use crate::xml::{self, Element};

/// 一个类别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    /// `intNN` 的编号。
    pub slot: usize,
    pub name: String,
    /// 封包（`image.int`）。
    pub int: String,
    /// 缺省扩展名（不含点）。
    pub ext: String,
    /// 散文件目录（相对游戏目录，可能有子目录 `sound\a`）。
    pub dir: String,
    /// 语音类别是谁的声音（`<VOICE>` 段的 `<voice>`，原样）。
    pub voice: Option<String>,
    /// 声音种类：`<VOICE>` 段这个类别的 `<group>` 在 `<SOUNDGROUP>` 里的 `<type>`（`bgm`、`se`、`voice`）。
    pub sound: Option<String>,
}

impl Category {
    /// 补全资源名 → (封包, 封包里的名字)；名字里带目录的原样返回（封包为空）。
    pub fn resolve(&self, name: &str) -> (String, String) {
        if name.char_indices().skip(1).any(|(_, c)| c == '/' || c == '\\') {
            return (String::new(), name.to_owned());
        }
        let last = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let full = if last.contains('.') { name.to_owned() } else { format!("{name}.{}", self.ext) };
        (self.int.clone(), full)
    }

    /// `resolve` 的反方向：扩展名是缺省的就去掉（`bg01a_111.hg3` → `bg01a_111`），否则原样。
    pub fn short(&self, member: &str) -> String {
        match member.rsplit_once('.') {
            Some((stem, ext)) if ext.eq_ignore_ascii_case(&self.ext) && !stem.contains('.') => stem.to_owned(),
            _ => member.to_owned(),
        }
    }
}

/// 变量区（`<GAME><flag>` 的 `local0`、`global0` …）：存档里的数值变量区按它编号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flags {
    /// `local0`、`local1`、`global0` …
    pub name: String,
    pub start: u32,
    pub count: u32,
}

impl Flags {
    pub fn is_global(&self) -> bool {
        self.name.starts_with("global")
    }
}

/// `startup.xml`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub categories: Vec<Category>,
    /// `needNN`：必需的类别槽位。
    pub required: Vec<usize>,
    pub flags: Vec<Flags>,
    /// `<APP><title>`、`<APP><brand>`。
    pub title: Option<String>,
    pub brand: Option<String>,
    /// `<SCREEN><width>` / `<height>`、`<fps>`。
    pub screen: Option<(u32, u32)>,
    pub fps: Option<u32>,
    /// `<FOLDER><save>`。
    pub save: Option<String>,
    /// `<SCRIPT><start>`：引擎启动时执行的系统脚本（`kcs.int/main.kcs` 这样的“封包/成员”）。
    pub start: Option<String>,
}

/// 引擎里各种编号的个数；较新的版本（如 NEKOPARA Vol. 3）使用 `int48` 之后的类别。
const INTS: usize = 64;
const NEEDS: usize = 32;
const VOICES: usize = 32;
const GROUPS: usize = 8;
const FLAGS: usize = 8;

/// `<前缀NN>` 这些子元素：(编号, 元素)，按编号排序。编号是两位数字（`digits` = 2）或一位。
fn numbered<'a>(e: &'a Element, prefix: &str, digits: usize, max: usize) -> Result<Vec<(usize, &'a Element)>> {
    let mut out: Vec<(usize, &Element)> = Vec::new();
    for c in &e.children {
        let Some(n) = c.name.strip_prefix(prefix).filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) else { continue };
        let i: usize = n.parse().with_context(|| c.name.clone())?;
        ensure!(
            n.len() == digits && i < max,
            "{}",
            trf!(
                "<{}>：引擎只读 {prefix} 的前 {max} 个（{digits} 位编号）",
                "<{}>: the engine only reads the first {max} {prefix} ({digits}-digit numbers)",
                c.name
            )
        );
        ensure!(out.iter().all(|o| o.0 != i), "{}", trf!("有几个 <{}>", "several <{}>", c.name));
        out.push((i, c));
    }
    out.sort_by_key(|o| o.0);
    Ok(out)
}

impl Table {
    /// 从 `startup.xml` 的字节读（编码照 XML 声明，没写是 cp932）。没有 `<INT>`、缺元素、数字不对都报错。
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let doc = xml::parse(bytes)?;
        let int = doc.child("INT")?.context(tr!("没有 <INT>（类别表）", "no <INT> (category table)"))?;
        let mut categories: Vec<Category> = Vec::new();
        for (slot, e) in numbered(int, "int", 2, INTS)? {
            let get = |n: &str| e.need(n).map(str::to_owned);
            let c = Category { slot, name: get("name")?, int: get("int")?, ext: get("ext")?, dir: get("dir")?, voice: None, sound: None };
            // 同名的类别要是同一个：按名字找才不会含糊。
            if let Some(o) = categories.iter().find(|o| !c.name.is_empty() && o.name.eq_ignore_ascii_case(&c.name)) {
                ensure!(
                    o.int.eq_ignore_ascii_case(&c.int) && o.ext.eq_ignore_ascii_case(&c.ext) && o.dir.eq_ignore_ascii_case(&c.dir),
                    "{}",
                    trf!("类别 {} 有两种写法（int{:02}、int{slot:02}）", "category {} is defined twice (int{:02}, int{slot:02})", c.name, o.slot)
                );
            }
            categories.push(c);
        }
        ensure!(!categories.is_empty(), "{}", tr!("<INT> 里没有类别", "<INT> has no categories"));
        let mut required = Vec::new();
        for (_, e) in numbered(int, "need", 2, NEEDS)? {
            let v: i64 = e.text.parse().ok().with_context(|| trf!("<{}> 的“{}”不是数字", "<{}>: \"{}\" is not a number", e.name, e.text))?;
            if let Ok(slot) = usize::try_from(v) {
                required.push(slot);
            }
        }

        // 声音种类：组号 → 种类；<VOICE> 的各通道给出类别、组号、是谁的声音。`<head>` 空的通道引擎不用。
        let mut groups: Vec<(i64, String)> = Vec::new();
        if let Some(sg) = doc.child("SOUNDGROUP")? {
            for (_, e) in numbered(sg, "group", 2, GROUPS)? {
                groups.push((e.number("id")?, e.need("type")?.to_owned()));
            }
        }
        if let Some(voice) = doc.child("VOICE")? {
            for (_, e) in numbered(voice, "v", 2, VOICES)? {
                if e.need("head")?.is_empty() {
                    continue;
                }
                let (cat, who, group) = (e.need("int")?, e.need("voice")?, e.number::<i64>("group")?);
                let kind = groups.iter().find(|g| g.0 == group).map(|g| g.1.clone());
                for c in categories.iter_mut().filter(|c| c.name.eq_ignore_ascii_case(cat)) {
                    if !who.is_empty() {
                        c.voice = Some(who.to_owned());
                    }
                    if let (Some(a), Some(b)) = (&c.sound, &kind)
                        && a != b
                    {
                        bail!("{}", trf!("类别 {cat} 的声音种类有两个：{a}、{b}", "category {cat} has two sound types: {a}, {b}"));
                    }
                    c.sound = c.sound.take().or_else(|| kind.clone());
                }
            }
        }

        let mut flags = Vec::new();
        if let Some(flag) = doc.at(&["GAME", "flag"])? {
            for kind in ["local", "global"] {
                for (_, e) in numbered(flag, kind, 1, FLAGS)? {
                    flags.push(Flags { name: e.name.clone(), start: e.number("start")?, count: e.number("count")? });
                }
            }
        }
        let text = |path: &[&str]| -> Result<Option<String>> { Ok(doc.at(path)?.map(|e| e.text.clone())) };
        let screen = doc.child("SCREEN")?;
        let size = match screen {
            Some(s) if s.child("width")?.is_some() || s.child("height")?.is_some() => Some((s.number("width")?, s.number("height")?)),
            _ => None,
        };
        let fps = match screen {
            Some(s) if s.child("fps")?.is_some() => Some(s.number("fps")?),
            _ => None,
        };
        Ok(Self {
            categories,
            required,
            flags,
            title: text(&["APP", "title"])?,
            brand: text(&["APP", "brand"])?,
            screen: size,
            fps,
            save: text(&["FOLDER", "save"])?,
            start: text(&["SCRIPT", "start"])?,
        })
    }

    /// 封包里的成员 → 虚拟路径（`image.int` + `bg01a_111.hg3` → `image:bg01a_111`；扩展名不是缺省的保留）。
    /// 封包不属于任何类别时返回 None。
    pub fn name_of(&self, int: &str, member: &str) -> Option<String> {
        let c = self.category_of(int)?;
        Some(format!("{}:{}", c.name, c.short(member)))
    }

    /// 散文件（相对游戏目录，如 `image\bg01a_111.hg3`）→ 虚拟路径；不在任何类别的散文件目录里返回 None。
    /// 目录嵌套时（`sound` 与 `sound\a`）取最里面的那个。
    pub fn name_of_loose(&self, rel: &str) -> Option<String> {
        let rel = rel.replace('/', "\\");
        let rel = rel.trim_start_matches('\\');
        let (c, dir_len) = self
            .categories
            .iter()
            .filter_map(|c| {
                let norm = c.dir.replace('/', "\\");
                let dir = norm.trim_matches('\\');
                if dir.is_empty() {
                    return None;
                }
                (rel.len() > dir.len() + 1 && rel.as_bytes()[dir.len()] == b'\\' && rel.get(..dir.len()).is_some_and(|d| d.eq_ignore_ascii_case(dir)))
                    .then_some((c, dir.len()))
            })
            .max_by_key(|(_, len)| *len)?;
        Some(format!("{}:{}", c.name, c.short(&rel[dir_len + 1..])))
    }

    /// 封包名 → 类别。没有，或者几个名字不同的类别共用这个封包（说不准是哪个）时是 None。
    pub fn category_of(&self, int: &str) -> Option<&Category> {
        let mut it = self.categories.iter().filter(|c| !c.int.is_empty() && !c.name.is_empty() && c.int.eq_ignore_ascii_case(int));
        let first = it.next()?;
        it.all(|c| c.name.eq_ignore_ascii_case(&first.name)).then_some(first)
    }

    /// 按名字找类别（不分大小写；同名的写法都一样，见 [`Table::parse`]）。
    pub fn find(&self, name: &str) -> Option<&Category> {
        self.categories.iter().find(|c| !c.name.is_empty() && c.name.eq_ignore_ascii_case(name))
    }

    /// `类别:名字` → (封包, 封包里的名字)。不是这种写法或类别不存在时返回 None。
    pub fn resolve(&self, spec: &str) -> Option<(String, String)> {
        let (cat, name) = spec.split_once(':')?;
        // `C:\…` 这样的盘符路径不算。
        if cat.len() < 2 {
            return None;
        }
        Some(self.find(cat)?.resolve(name.trim_start_matches(['\\', '/'])))
    }

    /// 实际用到的类别：名字非空、封包或散文件目录至少有一个（`exists` 判断文件 / 目录在不在）；同名的只列一次。
    pub fn used<'a>(&'a self, exists: impl Fn(&str) -> bool + 'a) -> impl Iterator<Item = &'a Category> + 'a {
        self.categories
            .iter()
            .enumerate()
            .filter(|(i, c)| !c.name.is_empty() && !self.categories[..*i].iter().any(|o| o.name.eq_ignore_ascii_case(&c.name)))
            .map(|(_, c)| c)
            .filter(move |c| exists(&c.int) || exists(&c.dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<document><INT><need00>0</need00><need01>-1</need01>\
        <int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00>\
        <int22 voice=\"A\"><name>pcm_a</name><int>pcm_a.int</int><ext>ogg</ext><dir>sound\\a</dir></int22></INT>\
        <!-- <INT><int01/></INT> -->\
        <SOUNDGROUP><group00><id>0</id><type>bgm</type></group00><group02><id>2</id><type>voice</type></group02></SOUNDGROUP>\
        <VOICE><v03 ch=\"A\"><head>a</head><group>2</group><int>pcm_a</int><voice>a　b</voice></v03>\
        <v04><head></head><group>0</group><int>pcm_a</int><voice>x</voice></v04></VOICE>\
        <APP><title>T</title></APP><SCREEN><width>1280</width><height>720</height></SCREEN>\
        <GAME><flag><max>2048</max><local0><start>0</start><count>512</count></local0>\
        <local1><start>1024</start><count>1024</count></local1><global0><start>512</start><count>512</count></global0></flag></GAME></document>";

    #[test]
    fn resolve_names() {
        let t = Table::parse(XML.as_bytes()).unwrap();
        assert_eq!(t.categories.len(), 2);
        assert_eq!(t.required, [0]);
        let image = t.find("IMAGE").unwrap();
        assert_eq!(image.resolve("bg01a_111"), ("image.int".into(), "bg01a_111.hg3".into()));
        assert_eq!(image.resolve("sample.KCS"), ("image.int".into(), "sample.KCS".into()));
        assert_eq!(image.resolve("folder/sample"), (String::new(), "folder/sample".into()));
        assert_eq!(t.resolve("pcm_a:A_HD_01_001"), Some(("pcm_a.int".into(), "A_HD_01_001.ogg".into())));
        assert_eq!(t.resolve("C:\\x"), None);
        assert_eq!(t.resolve("nope:x"), None);
        // 反方向：成员 / 散文件 → 虚拟路径，再补全回去是同一个文件。
        assert_eq!(t.name_of("IMAGE.INT", "bg01a_111.hg3").as_deref(), Some("image:bg01a_111"));
        assert_eq!(t.name_of("image.int", "x.png").as_deref(), Some("image:x.png"));
        assert_eq!(t.name_of("image.int", "a.b.hg3").as_deref(), Some("image:a.b.hg3"));
        assert_eq!(t.resolve("image:a.b.hg3"), Some(("image.int".into(), "a.b.hg3".into())));
        assert_eq!(t.name_of_loose("sound\\a\\A_01.ogg").as_deref(), Some("pcm_a:A_01"));
        assert_eq!(t.name_of_loose("imagex\\a.hg3"), None);
        assert_eq!(t.name_of("other.int", "x"), None);
        // 声音种类、是谁的声音（全角空格原样）；没有 <head> 的通道不算。
        let a = t.find("pcm_a").unwrap();
        assert_eq!((a.voice.as_deref(), a.sound.as_deref()), (Some("a　b"), Some("voice")));
        assert_eq!((image.voice.as_deref(), image.sound.as_deref()), (None, None));
        assert_eq!((t.title.as_deref(), t.brand.as_deref(), t.screen, t.fps), (Some("T"), None, Some((1280, 720)), None));
    }

    #[test]
    fn flag_regions() {
        let t = Table::parse(XML.as_bytes()).unwrap();
        let names: Vec<_> = t.flags.iter().map(|f| (f.name.as_str(), f.start, f.count, f.is_global())).collect();
        assert_eq!(names, [("local0", 0, 512, false), ("local1", 1024, 1024, false), ("global0", 512, 512, true)]);
    }

    #[test]
    fn newer_catsystem_accepts_int48() {
        let xml = XML.replace("int22", "int48");
        let table = Table::parse(xml.as_bytes()).unwrap();
        assert!(table.categories.iter().any(|c| c.slot == 48 && c.name == "pcm_a"));
    }

    /// 缺元素、数字不对、编号超出引擎的个数、同名不同写法都报错。
    #[test]
    fn bad_tables_are_errors() {
        for (from, to) in [
            ("<ext>hg3</ext>", ""),
            ("<need00>0</need00>", "<need00>x</need00>"),
            ("<need00>0</need00>", "<need40>0</need40>"),
            ("int22", "int64"),
            ("<name>pcm_a</name>", "<name>image</name>"),
            ("<start>1024</start>", "<start>a</start>"),
            ("<width>1280</width>", ""),
            ("local1", "local8"),
            ("<INT>", "<XINT>"),
        ] {
            let x = XML.replace(from, to);
            assert_ne!(x, XML);
            assert!(Table::parse(x.as_bytes()).is_err(), "{from} → {to}");
        }
    }

    /// 几个类别共用一个封包：名字不同时不认是哪个。
    #[test]
    fn shared_archives_are_ambiguous() {
        let add = |name: &str| {
            let x = XML.replace("</INT>", &format!("<int30><name>{name}</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int30></INT>"));
            Table::parse(x.as_bytes()).unwrap()
        };
        assert!(add("other").category_of("image.int").is_none());
        assert_eq!(add("image").category_of("image.int").unwrap().name, "image");
        assert_eq!(add("image").used(|_| true).count(), 2);
    }

    /// 样本游戏 `startup.xml` 解析测试。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_startup() {
        let dir = crate::samples::dir();
        let t = Table::parse(&std::fs::read(dir.join("config").join("startup.xml")).unwrap()).unwrap();
        assert_eq!(t.categories.len(), 48);
        let l = t.find("pcm_l").unwrap();
        assert_eq!((l.int.as_str(), l.ext.as_str(), l.dir.as_str()), ("pcm_l.int", "ogg", "sound\\l"));
        assert_eq!(t.resolve("image:bg01a_111"), Some(("image.int".into(), "bg01a_111.hg3".into())));
        let sound = |c: &str| t.find(c).and_then(|c| c.sound.clone());
        assert_eq!((sound("bgm").as_deref(), sound("se").as_deref(), sound("pcm_a").as_deref()), (Some("bgm"), Some("se"), Some("voice")));
        assert_eq!((t.screen, t.fps), (Some((1280, 720)), Some(60)));
        // 目录里写正斜杠或尾随反斜杠也能正确映射到虚拟路径。
        let t2 = Table::parse(b"<INT><int00><name>scene</name><ext>cst</ext><dir>data/scene/</dir></int00></INT>").unwrap();
        assert_eq!(t2.name_of_loose("data\\scene\\01.cst").as_deref(), Some("scene:01.cst"));
    }
}
