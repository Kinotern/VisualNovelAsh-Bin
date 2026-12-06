//! 脚本资源来源只读注释的标注、剥离与幂等性单元测试。

use super::*;

fn catalog() -> Catalog {
    let mut catalog = Catalog::new();
    catalog.add_loose("CG/NPlate.gr", 731548);
    catalog.add_loose("Wave/w00004702.ogg", 100);
    catalog.add_loose("Script/02DrawFc.dat", 200);
    catalog
}

#[test]
fn name_header_reports_actual_image_and_voice_without_changing_engine_bytes() {
    let source = ".encoding cp932\n.layout 1\n.seed 5A\nname(\"彩音\", plate=3, voice=\"w00004702\")\ncall_script(\"Start\", \"02DrawFc.dat\")\n";
    let named = annotate(source, &catalog(), "SCPACK.idx/sc02_02h.dat");
    assert!(named.contains("voice=\"Wave/w00004702.ogg\""), "{named}");
    assert!(named.contains("script=\"Script/02DrawFc.dat\""), "{named}");
    assert_eq!(strip(&named), source);
    assert_eq!(annotate(&named, &catalog(), "SCPACK.idx/sc02_02h.dat"), named);
    let old = crate::script::Script::from_text(source).unwrap().0;
    let new = crate::script::Script::from_text(&named).unwrap().0;
    assert_eq!(old, new);
}

#[test]
fn resource_comments_keep_joined_statements_and_literal_text() {
    let body = ".layout 1\r\n.seed 00\r\nload_image(\"_CG\", 2) \\\r\nload_image(_CG, 3)\r\n&1\"literal // @resource image=abc\"\r\n";
    let named = annotate(body, &catalog(), "main.dat");
    assert!(named.contains("image=runtime(\"_CG\")"));
    assert_eq!(strip(&named), body);
    assert!(matches!(strip(body), std::borrow::Cow::Borrowed(_)));
}

#[test]
fn fast_reject_matches_all_eight_resource_commands_and_skips_others() {
    let mut cat = catalog();
    cat.add_loose("Movie/op.mpg", 300);
    let source = concat!(
        ".layout 1\n",
        ".seed 00\n",
        "0(\"NPlate\", 1)\n",
        "LOAD_IMAGE(\"NPlate\", 2)\n",
        "engine_command_0(\"NPlate\", 3)\n",
        "41(\"Top\", \"02DrawFc.dat\")\n",
        "jump_script(\"Top\")\n",
        "42(\"Sub\", 0)\n",
        "49(1, \"NPlate\")\n",
        "set_save_thumbnail(1, \"NPlate\")\n",
        "61(0, \"op.mpg\")\n",
        "open_movie(0, \"op.mpg\")\n",
        "80(\"Worker\", \"02DrawFc.dat\")\n",
        "create_script_thread(\"Worker\", \"02DrawFc.dat\")\n",
        "100(\"w00004702\", 1)\n",
        "play_sound(\"w00004702\", 1)\n",
        "110(0, \"NPlate\")\n",
        "load_window_image(0, \"NPlate\")\n",
        "set_string(\"_x\", \"NPlate\")\n",
        "52(\"_x\", \"NPlate\")\n",
        "text(1, \"hello\")\n",
        "_x = 1 + 2\n",
        "$Label\n",
    );
    let annotated = annotate(source, &cat, "main.dat");
    let lines: Vec<&str> = annotated.lines().collect();
    // 8 条资源命令（16 行）均获得注释；其余 5 行非资源语句保持不变。
    for line in &lines[2..18] {
        assert!(line.contains(" // @resource "), "expected annotation on: {line}");
    }
    for line in &lines[18..] {
        assert!(!line.contains(" // @resource "), "unexpected annotation on: {line}");
    }
    assert_eq!(strip(&annotated), source);
}
