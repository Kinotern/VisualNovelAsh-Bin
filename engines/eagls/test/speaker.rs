//! EAGLS 说话人头命名格式解析、编辑与原生格式回编单元测试。

use super::*;

#[test]
fn named_speaker_headers_roundtrip_voice_mode_and_marker() {
    for raw in ["#彩音,3=w00004702", "#:NameSuffix,0", "!誰？=w01,4,7,9", "#葵,003=", "#男,女", "#絵夢=wave\\line", "#彩音"] {
        let named = format(raw).unwrap();
        assert_eq!(parse_named(&named).unwrap().raw(), raw);
    }
    assert_eq!(format("#彩音,3=w00004702").unwrap(), r#"name("彩音", plate=3, voice="w00004702")"#);
    assert!(parse_named(r#"speaker("彩音", voice="old", voice="new")"#).is_err());
}

#[test]
fn speaker_edits_rebuild_native_fields() {
    let mut header = parse_named(r#"speaker(":NameSuffix", name_plate=0, voice="v001", lip_layers=[4, @Lip])"#).unwrap();
    header.name = "彩音".into();
    assert_eq!(header.raw(), "#彩音,0=v001,4,@Lip");
}
