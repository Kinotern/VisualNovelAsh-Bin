//! 控制台、预览属性、帮助中的术语文案守卫：禁止口语化表述出现在源码字符串字面量中（注释除外）。

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

/// 禁用词 → 该用的说法。
const BANNED: &[(&str, &str)] = &[
    ("对上", "匹配 / 一致"),
    ("对得上", "匹配 / 一致"),
    ("对不上", "不匹配 / 不一致"),
    ("原样存放", "未压缩 / 不压缩存储"),
    ("写着", "标明 / 记录 / 出现"),
    ("哈希对", "哈希匹配 / 哈希校验一致"),
    ("被顶掉", "update"),
    ("盖过", "update"),
    ("读不了", "无法读取"),
    ("读不出", "无法读取"),
    ("读不懂", "无法解析"),
    ("写不了", "无法写入"),
    ("打不开", "无法打开"),
    ("放不了", "无法播放"),
    ("看不懂", "无法解析"),
    ("认不出", "无法识别"),
    ("认不得", "未知"),
    ("不是认得的", "不是已知的 / 不是支持的"),
    ("建不了", "无法创建"),
    ("改不了", "无法修改"),
    ("解不了", "无法解码 / 无法解压"),
    ("解不出", "无法解码"),
    ("拼不出", "无法合成"),
    ("算不出", "无法求值 / 无法确定"),
    ("分不出", "无法区分"),
    ("转不了", "无法转换"),
    ("没法", "无法"),
    ("跑不通", "执行失败"),
    ("写坏了", "格式无效"),
    ("坏了", "已损坏"),
    ("东西", "内容 / 项目"),
    ("放着", "存放 / 播放"),
    ("装不下", "无法装入"),
    ("不认识", "未知 / 无法识别"),
    ("查不了", "无法查询"),
    ("判不了", "无法判断"),
    ("加载不了", "无法加载"),
    ("没地方", "无可用位置"),
    ("没加载", "未加载"),
    ("取不到", "无法获取"),
    ("给了两次", "重复指定"),
    ("后面缺", "缺少参数值"),
    ("点一下", "单击"),
    ("读不到", "无法读取"),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            if name != "target" && !name.starts_with('.') {
                rust_files(&p, out);
            }
        } else if name.ends_with(".rs") {
            out.push(p);
        }
    }
}

/// 源码里的字符串字面量（普通的、原始的 `r"…"` / `r#"…"#`），跳过注释和字符字面量。
fn literals(src: &str) -> Vec<String> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            'r' if (c.get(i + 1) == Some(&'"') || c.get(i + 1) == Some(&'#')) && (i == 0 || !c[i - 1].is_alphanumeric() && c[i - 1] != '_') => {
                let mut j = i + 1;
                let mut hashes = 0;
                while c.get(j) == Some(&'#') {
                    hashes += 1;
                    j += 1;
                }
                if c.get(j) != Some(&'"') {
                    i += 1;
                    continue;
                }
                j += 1;
                let start = j;
                loop {
                    if j >= c.len() {
                        break;
                    }
                    if c[j] == '"' && (0..hashes).all(|h| c.get(j + 1 + h) == Some(&'#')) {
                        break;
                    }
                    j += 1;
                }
                out.push(c[start..j.min(c.len())].iter().collect());
                i = j + 1 + hashes;
            }
            '"' => {
                let mut j = i + 1;
                let mut s = String::new();
                while j < c.len() && c[j] != '"' {
                    if c[j] == '\\' {
                        j += 1;
                    }
                    if let Some(&ch) = c.get(j) {
                        s.push(ch);
                    }
                    j += 1;
                }
                out.push(s);
                i = j + 1;
            }
            // 字符字面量（'"'、'\''）不是字符串的开头；生命周期 `'a` 照常跳过。
            '\'' if c.get(i + 2) == Some(&'\'') => i += 3,
            '\'' if c.get(i + 1) == Some(&'\\') && c.get(i + 3) == Some(&'\'') => i += 4,
            _ => i += 1,
        }
    }
    out
}

#[test]
fn literal_scanner() {
    let src = "// 对上\nlet a = \"x对不上\"; /* \"写着\" */ let b = r#\"原样存放\"#; let c = '\"'; let d = \"ok\";";
    assert_eq!(literals(src), ["x对不上", "原样存放", "ok"]);
}

#[test]
fn no_colloquial_words_in_strings() {
    let mut files = Vec::new();
    for dir in ["crates", "engines"] {
        rust_files(&root().join(dir), &mut files);
    }
    let me = Path::new(file!()).file_name().unwrap().to_owned();
    let mut bad = Vec::new();
    for f in files.iter().filter(|f| f.file_name() != Some(me.as_os_str())) {
        let src = std::fs::read_to_string(f).unwrap_or_default();
        for lit in literals(&src) {
            for (word, use_instead) in BANNED {
                if lit.contains(word) {
                    let rel = f.strip_prefix(root()).unwrap_or(f).display().to_string();
                    bad.push(format!("{rel}: “{word}” → {use_instead}：{lit}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "字符串中存在口语化表述：\n{}", bad.join("\n"));
}

/// 禁止使用 `byte(s)`、`file(s)` 这类 `(s)` 英文复数写法，改用 `vnab_core::log::{items, noun, verb}`。
fn has_paren_s(lit: &str) -> bool {
    lit.as_bytes().windows(4).any(|w| w[0].is_ascii_alphabetic() && &w[1..] == b"(s)")
}

#[test]
fn no_paren_s_plurals_in_strings() {
    let mut files = Vec::new();
    for dir in ["crates", "engines"] {
        rust_files(&root().join(dir), &mut files);
    }
    let me = Path::new(file!()).file_name().unwrap().to_owned();
    let mut bad = Vec::new();
    for f in files.iter().filter(|f| f.file_name() != Some(me.as_os_str())) {
        let src = std::fs::read_to_string(f).unwrap_or_default();
        let hits: Vec<String> = literals(&src).into_iter().filter(|lit| has_paren_s(lit)).collect();
        if hits.is_empty() {
            continue;
        }
        let rel = f.strip_prefix(root()).unwrap_or(f).to_string_lossy().replace('\\', "/");
        for lit in hits {
            bad.push(format!("{rel}: 请用 log::items / log::noun / log::verb 替代 `(s)`：{lit}"));
        }
    }
    assert!(bad.is_empty(), "字符串里禁止 `(s)` 英文复数写法：\n{}", bad.join("\n"));
}
