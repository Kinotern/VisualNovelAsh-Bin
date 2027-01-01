//! A separate GPUI test process; no native windows, system input or network listener.
use crate::app::Browser;
use anyhow::{Context, Result, bail, ensure};
use gpui::{
    Bounds, Entity, Keystroke, Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollWheelEvent, TestAppContext, TouchPhase, VisualTestContext, point, px,
    size,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::BufRead,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(crate) static SESSION: OnceLock<PathBuf> = OnceLock::new();

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Target {
    Id { id: String },
    Text { text: String },
    Point { x: f32, y: f32 },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Open { path: PathBuf },
    Resize { width: u32, height: u32 },
    State,
    Shot,
    Click { target: Target },
    Right { target: Target },
    Hover { target: Target },
    Scroll { target: Target, dy: f32 },
    Key { key: String },
    Type { text: String },
    Wait { ms: u64 },
    Until { target: Target, ms: u64 },
    Path { path: Option<PathBuf> },
    Choose { paths: Option<Vec<PathBuf>> },
    Answer { button: String },
    Quit,
}

type Elements = Vec<(String, Bounds<Pixels>)>;
fn label(key: &str) -> Option<&str> {
    key.strip_prefix("text:")?.split_once(':').map(|(_, s)| s)
}
fn coords(b: Bounds<Pixels>) -> [f32; 4] {
    [b.origin.x.into(), b.origin.y.into(), b.size.width.into(), b.size.height.into()]
}

fn locate(target: &Target, els: &Elements, viewport: Bounds<Pixels>) -> Result<Point<Pixels>> {
    if let Target::Point { x, y } = target {
        let p = point(px(*x), px(*y));
        ensure!(viewport.contains(&p), "point outside viewport");
        return Ok(p);
    }
    let mut hits = els.iter().filter_map(|(id, b)| {
        let matches = match target {
            Target::Id { id: key } => key == id,
            Target::Text { text } => label(id) == Some(text),
            _ => false,
        };
        let clipped = b.intersect(&viewport);
        (matches && !clipped.is_empty()).then(|| clipped.center())
    });
    let p = hits.next().context("no visible match")?;
    ensure!(hits.next().is_none(), "ambiguous match; use a selector or coordinates");
    Ok(p)
}

fn draw(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.executor().advance_clock(Duration::from_millis(16));
    cx.run_until_parked();
    cx.update(|w, app| {
        w.refresh();
        w.draw(app).clear();
        Bounds { origin: Point::default(), size: w.viewport_size() }
    })
}

fn wait(cx: &mut VisualTestContext, ms: u64, target: Option<&Target>) -> Result<()> {
    ensure!(ms <= 600_000, "wait exceeds 10 minutes");
    let start = Instant::now();
    loop {
        let viewport = draw(cx);
        if let Some(t) = target
            && locate(t, &cx.frame_elements(), viewport).is_ok()
        {
            return Ok(());
        }
        if start.elapsed() >= Duration::from_millis(ms) {
            ensure!(target.is_none(), "timed out waiting for a unique target");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn state(cx: &mut VisualTestContext, browser: &Entity<Browser>, viewport: Bounds<Pixels>) -> Value {
    let mut elements = cx.frame_elements();
    elements.sort_by(|(a, p), (b, q)| p.origin.y.cmp(&q.origin.y).then(p.origin.x.cmp(&q.origin.x)).then(a.cmp(b)));
    let nodes: Vec<_> = elements
        .iter()
        .filter_map(|(id, b)| {
            let b = b.intersect(&viewport);
            if b.is_empty() {
                return None;
            }
            Some(match label(id) {
                Some(text) => json!({"text":text,"rect":coords(b)}),
                None => json!({"id":id,"rect":coords(b)}),
            })
        })
        .collect();
    let mut v = cx.read(|app| {
        let b = browser.read(app);
        let columns: Vec<_> = b
            .columns
            .iter()
            .map(|c| {
                json!({
                    "title":c.title,"count":c.view.len(),"selected":c.selected_item().map(|i|&i.name),
                    "loading":c.loading || c.deep_loading,"error":c.error
                })
            })
            .collect();
        json!({"columns":columns,"active":b.active,"password_prompt":b.unpack_prompt.is_some(),
            "preview_loading":b.preview_loading,"settings":b.show_settings,
            "running_tasks": b.console.tasks.iter().filter(|t|t.ended.is_none()).count()})
    });
    v["elements"] = Value::Array(nodes);
    v["viewport"] = json!(coords(viewport));
    v["path_picker"] = json!(cx.did_prompt_for_new_path());
    v["open_picker"] = json!(cx.path_options().map(|(files, folders, multiple)| json!({"files":files,"folders":folders,"multiple":multiple})));
    v["choices"] = json!(cx.prompt_choices());
    v["dialog"] = json!(cx.pending_prompt());
    v
}

fn step(cmd: Command, cx: &mut VisualTestContext, browser: &Entity<Browser>, dir: &Path, seq: usize) -> Result<Value> {
    let viewport = draw(cx);
    match cmd {
        Command::Open { path } => {
            ensure!(path.is_absolute() && path.exists(), "open requires an existing absolute path");
            browser.update(cx, |b, cx| if path.is_dir() { b.add_roots(vec![path], cx) } else { b.open_file(path, cx) });
        }
        Command::Resize { width, height } => {
            ensure!((760..=2560).contains(&width) && (480..=1600).contains(&height), "unsupported viewport");
            cx.simulate_resize(size(px(width as f32), px(height as f32)));
        }
        Command::Shot => {
            let name = format!("frame-{seq:04}.png");
            cx.frame_image().save(dir.join(&name))?;
            return Ok(json!({"png":name}));
        }
        Command::State => return Ok(state(cx, browser, viewport)),
        Command::Click { ref target } | Command::Right { ref target } | Command::Hover { ref target } | Command::Scroll { ref target, .. } => {
            let position = locate(target, &cx.frame_elements(), viewport)?;
            let modifiers = Modifiers::none();
            cx.simulate_mouse_move(position, None, modifiers);
            match cmd {
                Command::Scroll { dy, .. } => cx.simulate_event(ScrollWheelEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                    modifiers,
                    touch_phase: TouchPhase::Moved,
                }),
                Command::Hover { .. } => {}
                _ => {
                    let button = if matches!(cmd, Command::Right { .. }) { MouseButton::Right } else { MouseButton::Left };
                    cx.simulate_mouse_down(position, button, modifiers);
                    cx.simulate_mouse_up(position, button, modifiers);
                }
            }
        }
        Command::Key { key } => {
            ensure!(!key.is_empty() && !key.contains(char::is_whitespace) && Keystroke::parse(&key).is_ok(), "invalid key");
            cx.simulate_keystrokes(&key);
        }
        Command::Type { text } => {
            ensure!(text.len() <= 4096 && !text.contains(char::is_control), "expected short, single-line input");
            cx.simulate_input(&text);
        }
        Command::Wait { ms } => wait(cx, ms, None)?,
        Command::Until { target, ms } => wait(cx, ms, Some(&target))?,
        Command::Path { path } => {
            ensure!(cx.did_prompt_for_new_path(), "no pending save dialog");
            if let Some(p) = &path {
                ensure!(p.components().count() == 1 && p.file_name().is_some(), "choose a file name inside this session");
            }
            cx.simulate_new_path_selection(|_| path.map(|p| dir.join(p)));
        }
        Command::Choose { paths } => {
            let (files, folders, multiple) = cx.path_options().context("no open picker")?;
            if let Some(paths) = &paths {
                ensure!(!paths.is_empty() && (multiple || paths.len() == 1), "invalid path count");
                for p in paths {
                    ensure!(p.is_absolute() && ((files && p.is_file()) || (folders && p.is_dir())), "wrong file or directory type");
                }
            }
            ensure!(cx.choose_paths(paths), "picker closed");
        }
        Command::Answer { button } => {
            ensure!(cx.prompt_choices().contains(&button), "no matching dialog button");
            cx.simulate_prompt_answer(&button);
        }
        Command::Quit => return Ok(json!({"closed":true})),
    }
    draw(cx);
    Ok(Value::Null)
}

pub fn run(dir: &Path, input: impl BufRead, strict: bool, mut send: impl FnMut(Value) -> Result<()>) -> Result<()> {
    SESSION.set(dir.to_owned()).map_err(|_| anyhow::anyhow!("session already running"))?;
    vnab_core::i18n::init();
    vnab_media::link();
    vnab_core::plugin::load();
    let mut app = TestAppContext::offscreen(crate::theme::Assets)?;
    app.update(|cx| {
        crate::theme::set_dark(true);
        crate::input::bind_keys(cx);
        crate::app::bind_keys(cx);
    });
    let (browser, cx) = app.add_window_view(|window, cx| {
        let mut b = Browser::new(Vec::new(), window, cx);
        b.settings.audio_autoplay = false;
        b.settings.movie_sound = false;
        b
    });
    cx.simulate_resize(size(px(1280.), px(800.)));
    draw(cx);
    send(json!({"ready":true,"protocol":1,"mode":"agent-debug","desktop":false}))?;
    let result = (|| {
        for (i, line) in input.lines().enumerate() {
            let line = line?;
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.is_empty() {
                continue;
            }
            let seq = i + 1;
            let mut quit = false;
            let result = serde_json::from_str::<Command>(line).map_err(|_| anyhow::anyhow!("invalid command or fields")).and_then(|cmd| {
                quit = matches!(cmd, Command::Quit);
                step(cmd, cx, &browser, dir, seq)
            });
            match result {
                Ok(v) => send(json!({"seq":seq,"ok":true,"data":v}))?,
                Err(e) => {
                    send(json!({"seq":seq,"ok":false,"error":format!("{e:#}")}))?;
                    if strict {
                        bail!("command {seq} failed");
                    }
                }
            }
            if quit {
                break;
            }
        }
        Ok(())
    })();
    app.quit();
    result
}
