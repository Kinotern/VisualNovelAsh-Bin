use anyhow::{Result, bail};
use std::path::Path;
use vnab_core::Task;

fn print_entries(entries: Vec<vnab_archive::archives::Entry>) {
    for e in entries {
        let kind = if e.is_link_or_special() {
            "special"
        } else if e.is_password_protected() {
            "locked"
        } else if e.is_dir {
            "dir"
        } else {
            "file"
        };
        println!("{kind}\t{}\t{}", e.size, e.path.escape_debug());
    }
}

pub(crate) fn run(mode: &str, args: &[String]) -> Result<bool> {
    let embedded = mode == "stego";
    let task = Task::new(crate::term::Terminal::default());
    crate::with_current(&task, || {
        match args {
            [cmd, file] if cmd == "list" => {
                let path = Path::new(file);
                if embedded {
                    let list = vnab_archive::stego::list_task(path, &task)?;
                    if list.is_empty() {
                        println!("{}", tr!("未找到支持的内嵌文件。", "No supported embedded files found."));
                    }
                    for p in list {
                        println!("{}\t{}", p.size, p.name.escape_debug());
                    }
                } else {
                    print_entries(vnab_archive::archives::list_task(path, &task)?);
                }
            }
            [cmd, file, payload, members @ ..] if embedded && cmd == "inspect" => {
                print_entries(vnab_archive::stego::list_archive(Path::new(file), payload, members, &task)?);
            }
            [cmd, file, flag, dest] if cmd == "extract" && matches!(flag.as_str(), "-o" | "--out") && !dest.is_empty() => {
                let (path, dest) = (Path::new(file), Path::new(dest));
                let count = if embedded { vnab_archive::stego::extract(path, dest, &task)? } else { vnab_archive::archives::extract(path, dest, &task)? };
                println!("{}", trf!("已提取 {count} 个文件 → {}", "Extracted {count} files → {}", dest.display()));
            }
            [cmd, file, flag, dest, option]
                if embedded && cmd == "extract" && matches!(flag.as_str(), "-o" | "--out") && !dest.is_empty() && option == "--unpack" =>
            {
                let dest = Path::new(dest);
                let count = vnab_archive::stego::extract_contents(Path::new(file), dest, &task)?;
                println!("{}", trf!("已提取并解包 {count} 个文件 → {}", "Extracted and expanded {count} files → {}", dest.display()));
            }
            _ => bail!(
                "{}",
                trf!(
                    "用法：vnab-cli {mode} list <文件> 或 vnab-cli {mode} extract <文件> -o <新目录>（stego 可加 --unpack，也可用 stego inspect <视频> <内嵌归档> [内层归档 …]）",
                    "Usage: vnab-cli {mode} list FILE or vnab-cli {mode} extract FILE -o NEW_DIR (stego accepts --unpack; also stego inspect VIDEO PAYLOAD [NESTED …])"
                )
            ),
        }
        Ok(())
    })
}
