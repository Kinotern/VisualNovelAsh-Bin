//! 场景事件的转换：见 src/port_scene.rs。

use super::*;
use crate::port_text::Form;
use crate::script::Script;

fn lead(b: u8) -> bool {
    (0x81..=0xA0).contains(&b) || (0xE0..=0xFC).contains(&b)
}

/// 转换几个脚本（成员名, 正文），返回各场景的事件（不带 source）和收集的东西。
fn run(scripts: &[(&str, &str)]) -> (HashMap<String, Vec<toml::Table>>, Collected) {
    let cp = Codepage::Cp932;
    let markup = Markup { cp, lead: &lead, form: Some(Form::New) };
    let parsed: Vec<(String, String, Vec<u8>, ir::Script)> = scripts
        .iter()
        .map(|(m, b)| {
            let body = crate::text::encode(b, cp).unwrap();
            let s = Script { body: body.clone(), tail: [0, 0], labels: None };
            let ir = s.to_ir_with(cp).unwrap();
            ((*m).to_owned(), m.rsplit_once('.').unwrap().0.to_owned(), body, ir)
        })
        .collect();
    let mut targets = HashMap::new();
    let mut globals = Globals::default();
    for (m, scene, body, ir) in &parsed {
        targets.insert(m.to_lowercase(), Target { scene: scene.clone(), labels: table_labels(&ir.sections[0].raw) });
        globals.add(ir, body, &lead);
    }
    globals.finish();
    let sounds = HashMap::from([("bgm01".to_owned(), "wave/bgm01".to_owned()), ("se01".to_owned(), "wave/se01".to_owned())]);
    let movies = HashMap::new();
    let mut c = Collected::default();
    let mut out = HashMap::new();
    for (m, scene, body, ir) in &parsed {
        let ctx = Ctx {
            scene,
            member: m,
            origin: m,
            body,
            ir,
            cp,
            markup: &markup,
            comma: false,
            targets: &targets,
            globals: &globals,
            sounds: &sounds,
            movies: &movies,
        };
        let s = ctx.convert(&mut c).unwrap();
        for e in &s.events {
            vnab_core::port::check_event(e).unwrap_or_else(|x| panic!("{e:?}: {x}"));
        }
        let ev = s
            .events
            .into_iter()
            .map(|mut e| {
                e.remove("source");
                e
            })
            .collect();
        out.insert(scene.clone(), ev);
    }
    (out, c)
}

/// 事件的简写：`op`，加上关键字段。
fn brief(ev: &[toml::Table]) -> Vec<String> {
    ev.iter()
        .map(|e| {
            let op = e["op"].as_str().unwrap();
            let s = |k: &str| e.get(k).map(|v| v.to_string().trim_matches('"').to_owned()).unwrap_or_default();
            match op {
                "native" => format!("native {}{}", s("name"), if e.contains_key("core") { " core" } else { "" }),
                "label" => format!("label {}", s("name")),
                "goto" | "call" => format!("{op} {}", s("target")),
                "if" => {
                    let c = e["cond"].as_table().unwrap();
                    format!("if {} {} {} goto {}", c["var"].as_str().unwrap(), c["cmp"].as_str().unwrap(), c["value"], s("goto"))
                }
                "set" => format!("set {} {} {}", s("var"), s("operator"), s("value")),
                _ => op.to_owned(),
            }
        })
        .collect()
}

#[test]
fn if_else_chain() {
    let (out, _) = run(&[("a.dat", "$s\r\n120,0(_a,1,=,){\r\n&1\"x\"\r\n}0;122,1(_a,2,>,){\r\n&2\"y\"\r\n}1;121,2{\r\n&3\"z\"\r\n}2;\r\n%")]);
    assert_eq!(
        brief(&out["a"]),
        [
            "label s",
            "native if core",
            "if _a != 1 goto a:@b1-next",
            "native { core",
            "line",
            "native } core",
            "goto a:@b1-end",
            "label @b1-next",
            "native else_if core",
            "if _a <= 2 goto a:@b5-next",
            "native { core",
            "line",
            "native } core",
            "goto a:@b1-end",
            "label @b5-next",
            "native else core",
            "native { core",
            "line",
            "native } core",
            "label @b1-end",
            "end"
        ]
    );
}

#[test]
fn loops_break_continue() {
    let (out, _) = run(&[("a.dat", "123,0(_i,3,=,){\r\n_i=_i,1,+,\r\n120,1(_i,2,=,){\r\n125()\r\n}1;\r\n124()\r\n}0;\r\n123,2(0,){\r\n124()\r\n}2;")]);
    assert_eq!(
        brief(&out["a"]),
        [
            "label @b0-top",
            "native loop core",
            "if _i == 3 goto a:@b0-end",
            "native { core",
            "set _i += 1",
            "native if core",
            "if _i != 2 goto a:@b3-end",
            "native { core",
            "native continue core",
            "goto a:@b0-top",
            "native } core",
            "label @b3-end",
            "native break core",
            "goto a:@b0-end",
            "native } core",
            "goto a:@b0-top",
            "label @b0-end",
            // 条件是常数 0：一直循环，没有 if。
            "label @b9-top",
            "native loop core",
            "native { core",
            "native break core",
            "goto a:@b9-end",
            "native } core",
            "goto a:@b9-top",
            "label @b9-end"
        ]
    );
}

#[test]
fn blocks_that_stay_native() {
    // 条件写不成“变量 比较 常数”：整个 if 链不带 core，块里照常转换；里面的 break 找到的循环没转换，也不带 core。
    let (out, _) = run(&[("a.dat", "120,0(_a,_b,=,){\r\n_c=1,\r\n}0;121,1{\r\n}1;\r\n123,2(_a,_b,+,){\r\n124()\r\n}2;")]);
    assert_eq!(
        brief(&out["a"]),
        ["native if", "native {", "set _c = 1", "native }", "native else", "native {", "native }", "native loop", "native {", "native break", "native }"]
    );
    // 块里的正文有花括号（引擎跳块时会数到）、`}` 后面没有 `;`：不转换。
    let (out, _) = run(&[("a.dat", "120,0(_a,){\r\n&1\"{\"\r\n}0;\r\n120,1(_a,){\r\n}1\r\n")]);
    assert_eq!(brief(&out["a"]), ["native if", "native {", "line", "native }", "native if", "native {", "native }"]);
    // 单独的块（没有块头）：没有作用，带 core。
    let (out, _) = run(&[("a.dat", "{\r\n_a=1,\r\n}0;")]);
    assert_eq!(brief(&out["a"]), ["native { core", "set _a = 1", "native } core"]);
}

#[test]
fn jumps_and_strings() {
    let (out, c) = run(&[
        ("00Init.dat", "$init\r\n52(\"@DrawCall\",\"00Draw.dat\")\r\n52(\"_n\",\"zz\")\r\n"),
        ("00Draw.dat", "$DrawBG\r\n43()"),
        (
            "a.dat",
            "$s\r\n42(\"DrawBG\",@DrawCall)\r\n41(\"s\",0)\r\n41(\"S\",0)\r\n52(\"_n\",\"00Draw.dat\")41(\"DrawBG\",_n)\r\n$t\r\n41(\"DrawBG\",_n)\r\n42(\"DrawBG\",00draw.dat)\r\n41(_x,_y)",
        ),
    ]);
    assert_eq!(
        brief(&out["a"]),
        [
            "label s",
            "call 00Draw:DrawBG",
            "goto a:s",
            // 标签区分大小写（引擎用 strcmp）：找不到，native。
            "native jump_script",
            "set _n = 00Draw.dat",
            "goto 00Draw:DrawBG",
            "label t",
            // 标签之后不知道 _n 是什么（可能从别处跳来）。
            "native jump_script",
            "call 00Draw:DrawBG",
            "native jump_script"
        ]
    );
    assert!(c.unresolved.iter().any(|u| u.reference == "a:S"), "{:?}", c.unresolved.iter().map(|u| &u.reference).collect::<Vec<_>>());
}

/// 全游戏的字符串常数：目标名是变量的写入只在那个变量是声明过的字符串变量时算数（不然引擎求值是 NULL，不写）。
#[test]
fn string_constants() {
    let call = |init: &str| {
        let (out, _) = run(&[("00Init.dat", init), ("00Draw.dat", "$DrawBG\r\n43()"), ("a.dat", "42(\"DrawBG\",@DrawCall)")]);
        brief(&out["a"])
    };
    let base = "50(\"@DrawCall\",1)52(\"@DrawCall\",\"00Draw.dat\")";
    assert_eq!(call(base), ["call 00Draw:DrawBG"]);
    // 整型变量、带下标、:别的 当目标名：不写。
    assert_eq!(call(&format!("{base}153(_SelChoice)52(_x[1],\"a\")52(:Other,\"a\")")), ["call 00Draw:DrawBG"]);
    // 声明过的字符串变量当目标名、值不定：哪个都可能被写。
    assert_eq!(call(&format!("{base}50(\"_s\",1)59(\"_s\",\"%s\",_k,0,0,0,0)52(_s,\"zz\")")), ["native call_script"]);
    // 值是常数：只影响那一个变量。
    assert_eq!(call(&format!("{base}50(\"_s\",1)52(\"_s\",\"_other\")52(_s,\"zz\")")), ["call 00Draw:DrawBG"]);
    assert_eq!(call(&format!("{base}50(\"_s\",1)52(\"_s\",\"@DrawCall\")52(_s,\"zz\")")), ["native call_script"]);
    // 赋了两个不同的值、被别的命令写：不是常数。
    assert_eq!(call(&format!("{base}52(\"@DrawCall\",\"x.dat\")")), ["native call_script"]);
    assert_eq!(call(&format!("{base}54(\"@DrawCall\",\"abc\",0,1,_ok)")), ["native call_script"]);
}

#[test]
fn choices_and_sounds() {
    let (out, c) = run(&[(
        "a.dat",
        "52(\"_SelStr0\",\"助ける\")71(0,_SelStr0,\"\",1)71(1,\"逃げる\",\"\",1)72(_SelChoice,0,0,0,0)\r\n71(0,_unknown,\"\",1)72(_SelChoice,0,0,0,0)\r\n100(\"bgm01\",1,0,0,0)100(\"se01\",5,2,0,0)100(\"x\",3,2,0,0)100(\"x\",4,0,0,0)100(\"bgm01\",2,0,0,0)100(\"nope\",0,3,0,0)",
    )]);
    let ev = &out["a"];
    assert_eq!(
        brief(ev),
        [
            "set _selstr0 = 助ける",
            "native set_choice_text core",
            "native set_choice_text core",
            "choice",
            "native set_choice_text",
            "native show_choices",
            "music",
            "sound",
            "sound",
            "music",
            "native play_sound",
            "native play_sound"
        ]
    );
    let opts = ev[3]["options"].as_array().unwrap();
    assert_eq!(opts[1]["set"][0]["var"].as_str(), Some("_selchoice"));
    assert_eq!(opts[1]["set"][0]["value"].as_integer(), Some(1));
    assert_eq!(c.strings.choices.values().collect::<Vec<_>>(), ["助ける", "逃げる"]);
    assert_eq!((ev[6]["loop"].as_bool(), ev[6].get("fade_ms")), (Some(true), None));
    assert_eq!((ev[7]["loop"].as_bool(), ev[7]["fade_ms"].as_integer(), ev[7]["channel"].as_integer()), (Some(false), Some(2000), Some(2)));
    assert!(!ev[8].contains_key("resource") && !ev[9].contains_key("resource") && ev[9]["fade_ms"].as_integer() == Some(2000));
    assert!(c.unresolved.iter().any(|u| u.reference == "nope"));
}

#[test]
fn arguments_like_the_engine() {
    assert_eq!(str_arg(b"\"abc\"", &lead), Str::Lit(b"abc".to_vec()));
    assert_eq!(str_arg(b"0", &lead), Str::Lit(b"0".to_vec()));
    assert_eq!(str_arg(b"00Sound.dat", &lead), Str::Lit(b"00Sound.dat".to_vec()));
    assert_eq!(str_arg(b"@DrawCall", &lead), Str::Var("@drawcall".into()));
    assert_eq!(str_arg(b":namesuffix", &lead), Str::Player(1));
    assert_eq!(str_arg(b"NULL", &lead), Str::Null);
    assert_eq!(str_arg(b":Other", &lead), Str::Null, "别的 :名 引擎报错、是 NULL");
    assert_eq!(str_arg(b" \"a\"", &lead), Str::Lit(b" \"a\"".to_vec()), "引擎不去空白");
    assert_eq!(int_arg(b"12"), Some(Int::Lit(12)));
    assert_eq!(int_arg(b"\\"), Some(Int::Lit(0)), "默认值记号在别处是 0");
    assert_eq!(int_arg(b" -3x"), Some(Int::Lit(-3)));
    assert_eq!(int_arg(b"TRUE"), Some(Int::Lit(1)));
    assert_eq!(int_arg(b" _x"), Some(Int::Lit(0)), "空格开头的变量当数字");
    assert_eq!(int_arg(b"_X[2]"), Some(Int::Var("_x[2]".into())));
    assert_eq!(int_arg(b"_x[_y]"), None);
}

#[test]
fn generated_label_clash_is_an_error() {
    let cp = Codepage::Cp932;
    let markup = Markup { cp, lead: &lead, form: Some(Form::New) };
    let s = Script { body: b"$@b3-end\r\n".to_vec(), tail: [0, 0], labels: None };
    let ir = s.to_ir_with(cp).unwrap();
    let (targets, globals, sounds) = (HashMap::new(), Globals::default(), HashMap::new());
    let ctx = Ctx {
        scene: "a",
        member: "a.dat",
        origin: "a.dat",
        body: &s.body,
        ir: &ir,
        cp,
        markup: &markup,
        comma: false,
        targets: &targets,
        globals: &globals,
        sounds: &sounds,
        movies: &sounds,
    };
    assert!(ctx.convert(&mut Collected::default()).is_err());
}
