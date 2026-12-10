//! 控制台子系统入口；保留命令行输出和交互菜单，不加载图形界面。

#[macro_use]
extern crate vnab_core;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    vnab_core::i18n::init();
    if args.first().is_some_and(|arg| arg == "gui") {
        let launched = std::env::current_exe().and_then(|exe| {
            let name = if cfg!(windows) { "vnab.exe" } else { "vnab" };
            std::process::Command::new(exe.with_file_name(name)).args(&args).spawn()
        });
        match launched {
            Ok(_) => return,
            Err(e) => {
                eprintln!("{}", trf!("无法启动图形界面：{e}", "Cannot start the GUI: {e}"));
                std::process::exit(1);
            }
        }
    }
    vnab_media::link();
    vnab_core::plugin::load();
    std::process::exit(vnab_cli::main(&args));
}
