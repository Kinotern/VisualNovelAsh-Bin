//! 读 `startup.xml` 用的 XML 解析：元素、属性、文字、注释、处理指令、CDATA、字符引用；写得不对就报错。
//!
//! 引擎自己的读法（原版 cs2.exe `0x410070` / `0x40FE20`）：按一串元素名往下找，顶层只有一个 `document` 时先进到它里面，
//! 取到的是元素的文字。同名的引擎只用第一个；这里取值时遇到重复的元素就报错。

use anyhow::{Context, Result, bail, ensure};

use crate::text::{self, Codepage};

/// 一个元素。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
    /// 直接的文字（各段接起来，首尾空白去掉）。
    pub text: String,
}

impl Element {
    /// 名叫 `name` 的子元素；没有是 None，不止一个报错。
    pub fn child(&self, name: &str) -> Result<Option<&Element>> {
        let mut it = self.children.iter().filter(|c| c.name == name);
        let first = it.next();
        ensure!(it.next().is_none(), "{}", trf!("<{}> 里有几个 <{name}>", "<{}> has several <{name}> elements", self.name));
        Ok(first)
    }

    /// 按一串名字往下找。
    pub fn at(&self, path: &[&str]) -> Result<Option<&Element>> {
        let mut e = self;
        for p in path {
            match e.child(p)? {
                Some(c) => e = c,
                None => return Ok(None),
            }
        }
        Ok(Some(e))
    }

    /// 必须有的子元素的文字。
    pub fn need(&self, name: &str) -> Result<&str> {
        self.child(name)?.map(|c| c.text.as_str()).with_context(|| trf!("<{}> 里没有 <{name}>", "<{}> has no <{name}>", self.name))
    }

    /// 必须有的子元素的整数值。
    pub fn number<T: std::str::FromStr>(&self, name: &str) -> Result<T> {
        let v = self.need(name)?;
        v.parse().ok().with_context(|| trf!("<{}><{name}> 的“{v}”不是数字", "<{}><{name}>: \"{v}\" is not a number", self.name))
    }
}

/// 文件字节 → 引擎看到的顶层（顶层只有一个 `document` 时是它，否则是装着顶层元素的空元素）。
/// 编码：BOM，其次 XML 声明的 `encoding`，都没有时是引擎自己的 cp932；有解不出的字节就报错。
pub fn parse(bytes: &[u8]) -> Result<Element> {
    let (body, cp) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(rest) => (rest, Codepage::Utf8),
        None => match declared(bytes) {
            Some(name) => (bytes, Codepage::parse(&name).with_context(|| trf!("XML 声明的编码 {name}", "encoding {name} in the XML declaration"))?),
            None => (bytes, text::ENGINE),
        },
    };
    let mut s = text::decode(body, cp);
    if cp == Codepage::Cp932 {
        // Win32 codepage 932 accepts these single-byte vendor characters.
        // encoding_rs omits them; keep Windows XML behavior without changing
        // the encoding of unrelated paths/voice names in a mixed patch file.
        for (escaped, ch) in [("{\\x80}", '\u{0080}'), ("{\\xA0}", '\u{f8f0}'), ("{\\xFD}", '\u{f8f1}'), ("{\\xFE}", '\u{f8f2}'), ("{\\xFF}", '\u{f8f3}')] {
            s = s.replace(escaped, &ch.to_string());
        }
    }
    if let Some(bad) = text::undecodable(&s, cp) {
        bail!("{}", trf!("有不是 {} 的字节 {bad}", "bytes {bad} are not valid {}", cp.name()));
    }
    let mut p = Parser { s: &s, at: 0, line: 1 };
    let mut top = Element::default();
    p.content(&mut top, None)?;
    ensure!(!top.children.is_empty(), "{}", tr!("没有元素", "no elements"));
    if let [doc] = top.children.as_slice()
        && doc.name == "document"
    {
        return Ok(doc.clone());
    }
    Ok(top)
}

/// XML 声明里的 `encoding="…"`。
fn declared(bytes: &[u8]) -> Option<String> {
    let rest = bytes.strip_prefix(b"<?xml")?;
    let end = rest.windows(2).position(|w| w == b"?>")?;
    let decl = std::str::from_utf8(&rest[..end]).ok()?;
    let at = decl.find("encoding")?;
    let v = decl[at + "encoding".len()..].trim_start().strip_prefix('=')?.trim_start();
    let q = v.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    v[1..].split(q).next().map(str::to_owned)
}

struct Parser<'a> {
    s: &'a str,
    at: usize,
    line: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.at..]
    }

    fn line(&self) -> usize {
        self.line
    }

    fn advance(&mut self, n: usize) {
        self.line += self.s.as_bytes()[self.at..self.at + n].iter().filter(|&&b| b == b'\n').count();
        self.at += n;
    }

    /// 跳过到 `end` 为止（含），返回前面的内容。
    fn until(&mut self, end: &str) -> Result<&'a str> {
        let rest = self.rest();
        let n = rest.find(end).with_context(|| trf!("第 {} 行：缺少 {end}", "line {}: missing {end}", self.line()))?;
        self.advance(n + end.len());
        Ok(&rest[..n])
    }

    fn space(&mut self) {
        let rest = self.rest();
        self.advance(rest.len() - rest.trim_start().len());
    }

    fn name(&mut self) -> Result<&'a str> {
        let rest = self.rest();
        let n = rest.find(|c: char| c.is_whitespace() || "<>/=\"'".contains(c)).unwrap_or(rest.len());
        ensure!(n > 0, "{}", trf!("第 {} 行：缺少名字", "line {}: a name is missing", self.line()));
        self.advance(n);
        Ok(&rest[..n])
    }

    /// 元素内容，读到 `</name>`（顶层读到结尾）。
    fn content(&mut self, e: &mut Element, name: Option<&str>) -> Result<()> {
        let mut text = String::new();
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                ensure!(name.is_none(), "{}", trf!("缺少 </{}>", "missing </{}>", name.unwrap_or_default()));
                ensure!(text.trim().is_empty(), "{}", tr!("元素外面有文字", "text outside any element"));
                return Ok(());
            }
            if rest.starts_with("<!--") {
                self.until("-->")?;
            } else if rest.starts_with("<?") {
                self.until("?>")?;
            } else if rest.starts_with("<![CDATA[") {
                self.advance("<![CDATA[".len());
                text.push_str(self.until("]]>")?);
            } else if rest.starts_with("<!") {
                self.until(">")?;
            } else if rest.starts_with("</") {
                self.advance(2);
                let line = self.line();
                let close = self.until(">")?.trim();
                let open = name.with_context(|| trf!("第 {line} 行：多余的 </{close}>", "line {line}: stray </{close}>"))?;
                ensure!(close == open, "{}", trf!("第 {line} 行：<{open}> 由 </{close}> 结束", "line {line}: <{open}> is closed by </{close}>"));
                e.text = text.trim().to_owned();
                return Ok(());
            } else if rest.starts_with('<') {
                self.advance(1);
                let c = self.element()?;
                e.children.push(c);
            } else {
                let n = rest.find('<').unwrap_or(rest.len());
                text.push_str(&unescape(&rest[..n])?);
                self.advance(n);
            }
        }
    }

    /// `<` 之后的开始标签和内容。
    fn element(&mut self) -> Result<Element> {
        let mut e = Element { name: self.name()?.to_owned(), ..Element::default() };
        loop {
            self.space();
            let rest = self.rest();
            if rest.starts_with("/>") {
                self.advance(2);
                return Ok(e);
            }
            if rest.starts_with('>') {
                self.advance(1);
                let name = e.name.clone();
                self.content(&mut e, Some(&name))?;
                return Ok(e);
            }
            let key = self.name()?.to_owned();
            self.space();
            let line = self.line();
            let bad = || trf!("第 {line} 行：属性 {key} 写得不对", "line {line}: attribute {key} is malformed");
            ensure!(self.rest().starts_with('='), "{}", bad());
            self.advance(1);
            self.space();
            let q = self.rest().chars().next().filter(|c| matches!(c, '"' | '\'')).with_context(bad)?;
            self.advance(1);
            let v = unescape(self.until(&q.to_string())?)?;
            e.attrs.push((key, v));
        }
    }
}

/// 字符引用还原。
fn unescape(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let end = rest.find(';').with_context(|| trf!("“&{rest}”缺少分号", "\"&{rest}\" is missing a semicolon"))?;
        let name = &rest[..end];
        let code = |v: Option<u32>| v.and_then(char::from_u32).with_context(|| trf!("&{name}; 不是字符", "&{name}; is not a character"));
        out.push(match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => match (name.strip_prefix("#x"), name.strip_prefix('#')) {
                (Some(h), _) => code(u32::from_str_radix(h, 16).ok())?,
                (None, Some(d)) => code(d.parse().ok())?,
                _ => bail!("{}", trf!("未知实体 &{name};", "unknown entity &{name};")),
            },
        });
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_and_comments() {
        let d =
            parse(b"<?xml version=\"1.0\" encoding=\"Shift_JIS\"?>\n<document><a x=\"1\"><!-- <b>9</b> --><b>\x82\xa0 &amp; y</b></a><c/></document>").unwrap();
        assert_eq!(d.at(&["a", "b"]).unwrap().unwrap().text, "あ & y");
        assert_eq!(d.child("a").unwrap().unwrap().attrs, [("x".to_owned(), "1".to_owned())]);
        assert_eq!(d.need("c").unwrap(), "");
        assert!(d.need("z").is_err());
        assert!(d.number::<u32>("c").is_err());
        // 顶层不是 document：从顶层元素开始。
        assert!(parse(b"<INT><x>1</x></INT>").unwrap().at(&["INT", "x"]).unwrap().is_some());
    }

    #[test]
    fn bad_xml_is_an_error() {
        for bad in [&b"<a><b></a></b>"[..], b"<a>", b"</a>", b"<a x=1></a>", b"<a>&zz;</a>", b"<?xml encoding=\"nope\"?><a/>", b"<a>\x81</a>", b"", b"<a/>tail"]
        {
            assert!(parse(bad).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(parse(b"<a><b>1</b><b>2</b></a>").unwrap().at(&["a", "b"]).is_err());
    }

    #[test]
    fn cp932_windows_vendor_bytes_do_not_break_resource_paths() {
        let doc = parse(b"<?xml encoding='Shift_JIS'?><document><APP>\x80\xa0\xfd\xfe\xff</APP><INT><name>image</name></INT></document>").unwrap();
        assert_eq!(doc.need("APP").unwrap(), "\u{0080}\u{f8f0}\u{f8f1}\u{f8f2}\u{f8f3}");
        assert_eq!(doc.at(&["INT", "name"]).unwrap().unwrap().text, "image");
    }
}
