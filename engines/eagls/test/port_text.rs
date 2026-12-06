//! 正文写法的转换：见 src/port_text.rs。

use super::*;

fn lead(b: u8) -> bool {
    (0x81..=0xA0).contains(&b) || (0xE0..=0xFC).contains(&b)
}

fn sjis(s: &str) -> Vec<u8> {
    crate::text::encode(s, Codepage::Cp932).unwrap()
}

fn conv(form: Option<Form>, s: &str) -> Result<String> {
    Markup { cp: Codepage::Cp932, lead: &lead, form }.message(&sjis(s)).map(|c| c.text)
}

fn new(s: &str) -> String {
    conv(Some(Form::New), s).unwrap()
}

#[test]
fn codes_become_markup() {
    assert_eq!(new("あ(e)い(E)う"), "あ\nい\nう");
    assert_eq!(new("いきなり(y=まくし)捲し"), "いきなり{r:捲|まくし}し");
    assert_eq!(new("(y=きょう)筐(y=たい)体"), "{r:筐|きょう}{r:体|たい}");
    assert_eq!(new("あ(c=255,0,0)い(r)"), "あ{native:(c=255,0,0)}い{native:(r)}");
    assert_eq!(new("ひよこ(？)の"), "ひよこ{native:(？)}の");
    assert_eq!(new("a{b}\tc"), "a{{b}}c", "花括号写两个，TAB 引擎跳过");
    assert_eq!(new(":NameSuffixさん、:NamePrefixくん"), "{player:1}さん、{player:0}くん");
    assert_eq!(new("@SecondNameと_x[2]と_Y"), "{var:@secondname}と{var:_x[2]}と{var:_y}");
    assert_eq!(new("_x!!あ"), "{native:_x!!}あ", "不是变量名的写法");
    // 读不完的代码、CR：后面引擎不显示。
    assert_eq!(new("あ(eい"), "あ{native:(eい}");
    assert_eq!(new("あ\r\nい"), "あ{native:\\x0D\\x0Aい}");
    // 原样段（g2 以后 <…>）：里面的代码不解释。
    assert_eq!(new("ﾃﾗ<(*´Д｀)>"), "ﾃﾗ(*´Д｀)");
    let c = Markup { cp: Codepage::Cp932, lead: &lead, form: Some(Form::New) }.message(&sjis("あ(f=1)(y=ゆ)")).unwrap();
    assert_eq!((c.text.as_str(), c.natives), ("あ{native:(f=1)}{native:(y=ゆ)}", 2), "后面没有字的注音");
}

#[test]
fn ruby_lands_on_the_next_character() {
    // 注音和字之间的代码不占字；变量展开（字数不定）之后的字落不上。
    assert_eq!(new("(y=か)(c=1,2,3)漢"), "{native:(c=1,2,3)}{r:漢|か}");
    assert_eq!(new("(y=か)_x漢"), "{native:(y=か)}{var:_x}漢");
    // 同一个字上两个注音：后一个盖掉前一个。
    assert_eq!(new("(y=か)(y=き)漢"), "{native:(y=か)}{r:漢|き}");
    // 换行之后：g2 以后不算换行，落在后面那个字；old 连换行一起算，往后错开换行的个数。
    assert_eq!(new("あ(e)(y=か)漢字"), "あ\n{r:漢|か}字");
    assert_eq!(conv(Some(Form::Old), "あ(e)(y=か)漢字").unwrap(), "あ\n漢{r:字|か}");
    assert_eq!(conv(Some(Form::Old), "(e)(y=か)漢").unwrap(), "\n{native:(y=か)}漢");
    assert!(conv(None, "あ(e)(y=か)漢").is_err(), "不知道是哪一代");
    assert_eq!(conv(None, "(y=か)漢(e)").unwrap(), "{r:漢|か}\n", "换行在后面时两代一样");
    // 注音里、字上有写不进去的东西：native。
    assert_eq!(new("(y=a|b)漢"), "{native:(y=a|b)}漢");
    assert_eq!(new("(y=か){"), "{native:(y=か)}{{");
}

#[test]
fn generations_differ() {
    // `<` 在 old 是普通字；`"` 在 g2 以后是普通字；变量名 old 不在 ( 停。
    assert_eq!(conv(Some(Form::Old), "a<b>").unwrap(), "a<b>");
    assert_eq!(conv(Some(Form::Old), "a\"(e)\"b").unwrap(), "a(e)b");
    assert_eq!(new("a\"b"), "a\"b");
    assert_eq!(new("_x(e)あ"), "{var:_x}\nあ");
    assert_eq!(conv(Some(Form::Old), "_x(e)あ").unwrap(), "{native:_x(e)}あ");
    assert!(conv(None, "a<b>").is_err());
    assert!(conv(None, "_x(e)").is_err());
    assert_eq!(conv(None, "あ(e)い").unwrap(), "あ\nい");
}

#[test]
fn undecodable_and_plain() {
    let m = Markup { cp: Codepage::Cp932, lead: &lead, form: Some(Form::New) };
    // 两种编码的同一个字（NEC 选定 IBM 扩展）解成那个字；解不出的字节写 \xHH。
    let c = m.message(&[0xED, 0x9D]).unwrap();
    assert_eq!((c.text.chars().count(), c.natives), (1, 0), "{}", c.text);
    assert_eq!(m.message(&[0x82, 0xA0, 0x80]).unwrap().text, "あ{native:\\x80}");
    // 只显示的文字：代码照写，花括号写两个。
    let p = m.plain(&sjis("助ける(e){x}"));
    assert_eq!((p.text.as_str(), p.natives), ("助ける(e){{x}}", 0));
    for t in ["あ(e)い", "(y=か)漢", "{", "_x!!", "あ\r"] {
        vnab_core::port::check_text(&new(t)).unwrap_or_else(|e| panic!("{t}: {e}"));
    }
}

#[test]
fn variable_ids() {
    assert_eq!(var_id("_SelChoice").as_deref(), Some("_selchoice"));
    assert_eq!(var_id("_a[0]").as_deref(), Some("_a"));
    assert_eq!(var_id("@b[12]").as_deref(), Some("@b[12]"));
    assert_eq!(var_id(":GameCount").as_deref(), Some(":gamecount"));
    for bad in ["_", "x", "_a[b]", "_a[1", "_a b", "_a[]"] {
        assert_eq!(var_id(bad), None, "{bad}");
    }
}
