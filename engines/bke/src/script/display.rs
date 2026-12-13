use super::{Operation, Script, Value};

pub(super) fn value(v: &Value) -> String {
    match v {
        Value::None => "void".into(),
        Value::Integer(n) => n.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Literal(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r")),
        Value::Expression(s) => format!("({s})"),
        Value::Vector(v) => format!("[{}]", v.iter().map(value).collect::<Vec<_>>().join(", ")),
    }
}

fn named(args: &super::code::Arguments) -> String {
    args.iter().map(|(k, v)| format!("{k}={}", value(v))).collect::<Vec<_>>().join(" ")
}

pub fn lines(script: &Script) -> Vec<String> {
    let mut out = vec![
        tr!("BKEngine 脚本阅读", "BKEngine script reader").into(),
        tr!(
            "字符串加引号，表达式用圆括号。L 为源行，@ 为指令偏移。",
            "Quoted values are strings; parentheses denote expressions. L is source line; @ is bytecode offset."
        )
        .into(),
        String::new(),
    ];
    let mut labels = script.labels.iter().peekable();
    for row in &script.instructions {
        while labels.peek().is_some_and(|(at, _)| *at <= row.offset) {
            let (_, label) = labels.next().unwrap();
            out.push(label.clone());
        }
        let body = match &row.operation {
            Operation::Call { name, args } => format!("[{name} {}]", named(args)),
            Operation::Native { hash, args, named: params, result } => {
                let name = native_name(*hash).map(str::to_owned).unwrap_or_else(|| format!("native_{hash:08X}"));
                let mut values: Vec<String> = args.iter().map(value).collect();
                while values.last().is_some_and(|v| v == "void") {
                    values.pop();
                }
                if !params.is_empty() {
                    values.push(named(params));
                }
                format!("{}[{name} {}]", result.as_ref().map(|r| format!("{r} = ")).unwrap_or_default(), values.join(", "))
            }
            Operation::Macro { name, file, label, defaults } => format!("[macro {name} file=\"{file}\" label=\"{label}\" {}]", named(defaults)),
            Operation::Text(s) => s.clone(),
            Operation::Eval(s) => format!("[eval] {s}"),
            Operation::Control { name, operands } => format!("[{name} {}]", operands.join(" | ")),
            Operation::Return => "[return]".into(),
            Operation::Operand(v) => format!("[operand] {}", value(v)),
        };
        for (i, line) in body.lines().enumerate() {
            out.push(if i == 0 { format!("L{:04} @{:<6X} {line}", script.source_line(row.offset), row.offset) } else { format!("                  {line}") });
        }
    }
    if let Some(warning) = &script.warning {
        out.push(format!("{}: {warning}", tr!("正文解析在此停止，以下保留常量池", "Decoding stopped here; constants are retained below")));
        for (offset, s) in &script.strings {
            out.push(format!("#{offset}: {s}"));
        }
    }
    out
}

// Names verified against FNV IDs and the executable's native registration strings.
fn native_name(hash: u32) -> Option<&'static str> {
    const NAMES: &[&str] = &[
        "r",
        "l",
        "er",
        "eval",
        "sprite",
        "addto",
        "trans",
        "pretrans",
        "se",
        "bgm",
        "wait",
        "action",
        "event",
        "waitbutton",
        "textsprite",
        "remove",
        "anchor",
        "waittrans",
        "buttonex",
        "deleteevent",
        "layer",
        "savepoint",
        "textoff",
        "particle",
        "stop",
        "textstyle",
        "load",
        "effect",
        "animate",
        "spriteopt",
        "textwindow",
        "texton",
        "save",
        "quit",
        "button",
        "sliderex",
        "waitaction",
        "click",
        "video",
        "text",
        "history",
        "inputboxex",
        "removeall",
        "waitallaction",
        "textcursor",
        "stopaction",
        "waitse",
        "restorefont",
        "textspeed",
        "screenshot",
        "storefont",
        "p",
        "voice",
        "waitvoice",
        "stopallaction",
        "checkboxex",
        "savetoimage",
    ];
    NAMES.iter().copied().find(|s| crate::names::hash(s) == hash)
}
