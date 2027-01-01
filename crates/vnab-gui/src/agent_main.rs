//! Dedicated local driver. Pipes or a JSONL file only, never a desktop window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{
        fs,
        io::{self, BufRead, Write},
        path::PathBuf,
    };
    let mut args = std::env::args_os().skip(1);
    let session = PathBuf::from(args.next().context("usage: vnab-agent-debug NEW_SESSION_DIR [script.jsonl]")?);
    let script = args.next();
    ensure!(args.next().is_none(), "unexpected argument");
    let input: Box<dyn BufRead> = match &script {
        Some(path) => Box::new(io::BufReader::new(fs::File::open(path)?)),
        None => Box::new(io::stdin().lock()),
    };
    fs::create_dir(&session).context("choose a NEW session directory under an existing parent")?;
    let session = session.canonicalize()?;
    let mut transcript = fs::File::create_new(session.join("events.jsonl"))?;
    for (name, dir) in [("APPDATA", "settings"), ("LOCALAPPDATA", "local"), ("VNAB_CACHE_DIR", "cache"), ("TEMP", "tmp"), ("TMP", "tmp")] {
        let path = session.join(dir);
        fs::create_dir_all(&path)?;
        // SAFETY: Windows-only, at process entry before any worker or GPUI starts.
        unsafe {
            std::env::set_var(name, path);
        }
    }
    let mut stdout = io::stdout();
    let result = vnab_gui::agent_debug::run(&session, input, script.is_some(), |line| {
        writeln!(transcript, "{line}")?;
        transcript.flush()?;
        if script.is_none() {
            writeln!(stdout, "{line}")?;
            stdout.flush()?;
        }
        Ok(())
    });
    if let Err(e) = &result {
        writeln!(transcript, "{}", serde_json::json!({"fatal":format!("{e:#}")}))?;
    }
    result
}

#[cfg(not(windows))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("agent-debug currently requires Windows DirectWrite")
}
