//! EAGLS 脚本命名命令别名双向映射与原字节回编测试。

use super::*;
use crate::{
    script::Script,
    text::{self, Codepage},
};

#[test]
fn aliases_are_bijective_and_preserve_opaque_numeric_commands() {
    let mut numbers = std::collections::BTreeSet::new();
    let mut names = std::collections::BTreeSet::new();
    for command in COMMANDS {
        assert!(numbers.insert(command.number));
        assert!(names.insert(command.name));
        assert_eq!(command_name(command.number), Some(command.name));
        assert_eq!(command_number(command.name), Some(command.number));
    }
    let native = "52(\"_CCName\", \"cha02\") \\\n42(\"Start\", \"02DrawFc.dat\")\n100(\"hse01\", 1, 4, 0, 0)\n00052(\"n\", \"a\")\n999()\n";
    let named = command_names(native, true);
    assert!(named.contains("set_string(\"_CCName\", \"cha02\")"));
    assert!(named.contains("call_script(\"Start\", \"02DrawFc.dat\")"));
    assert!(named.contains("play_sound(\"hse01\", 1, 4, 0, 0)"));
    assert!(named.contains("engine_command_00052("));
    assert!(named.contains("engine_command_999("));
    assert_eq!(command_names(&named, false), native);
}

#[test]
fn alias_transform_skips_text_speaker_labels_and_raw_records() {
    let source = concat!(
        "; 52(\"a\",\"b\")\n",
        "#Call(42)\n",
        "$set_string(\"a\", \"b\")\n",
        "&12\"52(a,b)\"\n",
        "\u{60}52(\"_x\",\"kept\")\u{60}\n",
        "speaker(\"彩音\", name_plate=3, voice=\"w00004702\")\n",
        "name(\"彩音\", plate=3, voice=\"w00004702\")\n",
        "_x = call_script\n",
    );
    assert_eq!(command_names(source, true), source);
    assert_eq!(command_names(source, false), source);
}

#[test]
fn named_commands_and_speaker_roundtrip_exact_bytes() {
    let body = "$Start\n52(\"_CCName\",\"cha02\")42(\"Start\",\"02DrawFc.dat\")\r\n#彩音,3=w00004702\r\n100(\"hse01\",1,4,0,0)\r\n&2902\"台詞\"\r\n";
    let original = Script { body: text::encode(body, Codepage::Cp932).unwrap(), tail: [0, 0xab], labels: None };
    let exported = original.to_text("test.dat", Codepage::Cp932);
    assert!(exported.contains("set_string("), "{exported}");
    assert!(exported.contains("call_script("), "{exported}");
    assert!(exported.contains("play_sound("), "{exported}");
    let (again, _) = Script::from_text(&exported).unwrap();
    assert_eq!(again, original);
    let legacy = command_names(&exported, false);
    assert_eq!(Script::from_text(&legacy).unwrap().0, original);
    let edited = exported.replace("play_sound(\"hse01\"", "play_sound(\"hse02\"");
    let (edited, _) = Script::from_text(&edited).unwrap();
    assert!(text::decode(&edited.body, Codepage::Cp932).contains("100(\"hse02\",1,4,0,0)"));
}
