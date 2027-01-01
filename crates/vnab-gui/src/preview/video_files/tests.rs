use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use vnab_core::browse::Loc;

use super::Browser;
use crate::menu::BrowserAction;
use crate::preview::VideoState;

fn until(cx: &mut VisualTestContext, browser: &Entity<Browser>, note: &str, mut ready: impl FnMut(&Browser) -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        cx.executor().advance_clock(Duration::from_millis(32));
        cx.run_until_parked();
        if cx.read(|app| ready(browser.read(app))) {
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            });
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "timed out: {note}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn click(cx: &mut VisualTestContext, selector: &'static str) -> Result<()> {
    let bounds = cx.debug_bounds(selector).with_context(|| format!("not rendered: {selector}"))?;
    ensure!(bounds.size.width > px(0.) && bounds.size.height > px(0.), "empty control bounds: {selector}");
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::none());
    cx.simulate_click(bounds.center(), Modifiers::none());
    Ok(())
}

fn video(b: &Browser) -> Option<&VideoState> {
    b.preview.as_ref()?.video.as_ref()
}

fn auto_mounted(b: &Browser, file: &Path) -> bool {
    b.preview.is_none()
        && !b.preview_loading
        && b.columns.last().is_some_and(|col| {
            matches!(&col.loc, Some(Loc::Path(path)) if path==file) && !col.items.is_empty() && col.items.iter().all(|i| crate::vfs::mounted(&i.loc))
        })
}

fn is_previewing(b: &Browser, file: &Path) -> bool {
    b.preview.as_ref().is_some_and(|p| matches!(&p.loc, Loc::Path(path) if path.file_name() == file.file_name()))
}

fn has_open_video(b: &Browser, file: &Path) -> bool {
    is_previewing(b, file) && video(b).is_some_and(|v| v.player.is_some() && v.image.is_some())
}

#[test]
#[ignore = "requires VNAB_TEST_EMBEDDED_VIDEO, VNAB_TEST_PLAIN_VIDEO, isolated settings/cache, the media DLL and 7-Zip"]
fn open_embedded_zip_then_play_plain_video_offscreen() -> Result<()> {
    let real = PathBuf::from(std::env::var_os("VNAB_TEST_EMBEDDED_VIDEO").context("missing embedded video fixture")?);
    let plain = PathBuf::from(std::env::var_os("VNAB_TEST_PLAIN_VIDEO").context("missing ordinary video fixture")?);
    // Browser persists its normal settings and remembers opened folders.
    std::env::var_os("VNAB_TEST_ISOLATED_SETTINGS").context("set VNAB_TEST_ISOLATED_SETTINGS only with an isolated APPDATA")?;
    let root = plain.parent().context("missing test input folder")?.to_path_buf();
    let mut app = TestAppContext::single();
    let (browser, cx) = app.add_window_view(move |window, cx| Browser::new(vec![root], window, cx));
    cx.simulate_resize(size(px(1500.), px(900.)));
    browser.update(cx, |b, cx| {
        b.settings.audio_autoplay = true;
        b.settings.studio_dock = false;
        b.open_file(real.clone(), cx);
    });

    const INNER: &str = "【安卓直装】乐园／euphoria／ユーフォリア【精翻】 [萌你妹汉化组] .zip";
    const APK: &str = "euphoria（骁龙处理器可用）.apk";
    until(cx, &browser, "automatic MP4 column", |b| auto_mounted(b, &real))?;
    ensure!(cx.debug_bounds("video-file-list").is_none() && cx.debug_bounds("mount-embedded").is_none() && cx.debug_bounds("video-play").is_none());
    let action = cx
        .read(|app| {
            let b = browser.read(app);
            let depth = b.columns.len() - 2;
            Some(BrowserAction::PreviewOriginal { depth, item: b.columns[depth].selected_item()?.clone() })
        })
        .context("missing selected MP4")?;
    cx.update(|window, app| {
        browser.update(app, |b, cx| {
            b.settings.audio_autoplay = false;
            b.menu_action(action, window, cx)
        })
    });
    until(cx, &browser, "explicit original video", |b| has_open_video(b, &real))?;
    browser.update(cx, |b, cx| b.open_file(real.clone(), cx));
    until(cx, &browser, "reselecting automatically remounts", |b| auto_mounted(b, &real))?;
    cx.simulate_resize(size(px(960.), px(680.)));
    select_member(cx, &browser, INNER)?;
    until(cx, &browser, "APK in a regular nested column", |b| {
        b.columns.last().is_some_and(|c| c.items.iter().any(|i| i.name == APK && i.size == 3_685_321_521 && crate::vfs::mounted(&i.loc)))
    })?;
    println!("Main browser mounted MP4 -> ZIP -> APK");
    browser.update(cx, |b, cx| {
        b.settings.audio_autoplay = false;
        b.open_file(plain.clone(), cx);
    });
    until(cx, &browser, "ordinary video opened with scan complete", |b| {
        has_open_video(b, &plain) && b.columns.iter().all(|c| !matches!(&c.loc, Some(Loc::Path(path)) if path==&plain || path==&real))
    })?;
    ensure!(
        cx.debug_bounds("video-embedded-files").is_none() && cx.debug_bounds("video-file-list").is_none(),
        "ordinary video unexpectedly shows an embedded-files entry point"
    );
    let paused_frame = cx.read(|app| video(browser.read(app)).and_then(|v| v.image.clone())).context("first frame missing")?;
    browser.update(cx, |b, _| {
        if let Some(v) = b.preview.as_mut().and_then(|p| p.video.as_mut()) {
            v.set_volume(0.);
        }
    });
    click(cx, "video-play")?;
    until(cx, &browser, "ordinary video has advanced by at least half a second", |b| {
        video(b).is_some_and(|v| v.playing() && v.seconds() > 0.5 && v.image.as_ref().is_some_and(|frame| !Arc::ptr_eq(frame, &paused_frame)))
    })?;
    ensure!(
        cx.debug_bounds("video-embedded-files").is_none() && cx.debug_bounds("video-file-list").is_none(),
        "embedded-files entry point shown during ordinary playback"
    );
    let seconds = cx.read(|app| video(browser.read(app)).map_or(0.0, VideoState::seconds));
    println!("Ordinary video produced new frames at {seconds:.3} s without an embedded-files entry point");
    app.quit();
    Ok(())
}

#[test]
#[ignore = "opt-in NDM6E real media, shipped PSWBook, fresh output directory and 7-Zip"]
fn ndm6e_direct_unpack_prompt_count() -> Result<()> {
    use super::prompt::PasswordTarget;
    use crate::app::TaskOutcome;
    let source = PathBuf::from(std::env::var_os("VNAB_TEST_LOCKED_VIDEO").context("missing real video")?);
    let root = PathBuf::from(std::env::var_os("VNAB_TEST_UNPACK_ROOT").context("missing isolated output root")?);
    let output = root.join("【PC】EUPHORIA");
    ensure!(root.is_dir() && !output.try_exists()? && std::env::var_os("VNAB_TEST_ISOLATED_SETTINGS").is_some());
    ensure!(source.file_name().is_some_and(|n| n.to_string_lossy().starts_with("NDM6E_")) && std::env::var_os("VNAB_TEST_PSWBOOK").is_some());
    let mut app = TestAppContext::single();
    app.update(|cx| {
        crate::input::bind_keys(cx);
        crate::app::bind_keys(cx);
    });
    let (browser, cx) = app.add_window_view(move |window, cx| Browser::new(vec![root], window, cx));
    cx.simulate_resize(size(px(1500.), px(900.)));
    browser.update(cx, |b, cx| b.open_file(source.clone(), cx));
    until(cx, &browser, "real MP4 column", |b| auto_mounted(b, &source))?;
    ensure!(cx.debug_bounds("video-file-locked:【PC】EUPHORIA.zip").is_some());
    cx.update(|window, app| browser.update(app, |b, cx| b.menu_action(BrowserAction::ExpandStego(source.clone()), window, cx)));
    until(cx, &browser, "direct unpack prompt", |b| b.unpack_prompt.is_some())?;
    ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| {
        matches!(&p.target, PasswordTarget::Unpack(q) if q.name == "【PC】EUPHORIA.zip" && q.source == source &&
            q.destination == source.with_file_name("【PC】EUPHORIA"))
    })));
    click(cx, "choose-unpack-path")?;
    let dest = output.clone();
    cx.simulate_new_path_selection(move |_| Some(dest));
    until(cx, &browser, "isolated output selected", |b| {
        b.unpack_prompt.as_ref().is_some_and(|p| matches!(&p.target, PasswordTarget::Unpack(q) if q.destination == output))
    })?;
    click(cx, "archive-password-preset-1")?;
    ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.selected == Some(1) && p.input.read(app).text() == "acgs")));
    let start = Instant::now();
    cx.simulate_keystrokes("enter");
    println!("NDM6E -> 【PC】EUPHORIA.zip: selected shipped preset #2, Enter once");
    loop {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        let (prompt, ended) = cx.read(|app| {
            let b = browser.read(app);
            (b.unpack_prompt.is_some(), b.console.tasks.iter().find(|t| t.title.contains("【PC】EUPHORIA.zip")).and_then(|t| t.ended.clone()))
        });
        ensure!(!prompt, "unexpected second password prompt");
        if let Some((outcome, elapsed)) = ended {
            ensure!(matches!(outcome, TaskOutcome::Done), "direct unpack failed: {outcome:?}");
            println!("Direct unpack completed in {elapsed:.2}s with one Enter -> {}", output.display());
            break;
        }
        ensure!(start.elapsed() < Duration::from_secs(600), "real unpack timed out");
        std::thread::sleep(Duration::from_millis(50));
    }
    ensure!(output.join("EUPHORIA").is_dir(), "missing game directory");
    app.quit();
    Ok(())
}

#[test]
#[ignore = "opt-in nested archive with a different inner password"]
fn different_inner_password_prompts_only_for_the_inner_layer() -> Result<()> {
    use super::prompt::PasswordTarget;
    let source = PathBuf::from(std::env::var_os("VNAB_TEST_DIFFERENT_VIDEO").context("missing different-password fixture")?);
    let root = PathBuf::from(std::env::var_os("VNAB_TEST_UNPACK_ROOT").context("missing isolated output root")?);
    let output = root.join("【PC】EUPHORIA");
    let mut app = TestAppContext::single();
    app.update(|cx| {
        crate::input::bind_keys(cx);
        crate::app::bind_keys(cx);
    });
    let (browser, cx) = app.add_window_view(move |window, cx| Browser::new(vec![root], window, cx));
    cx.simulate_resize(size(px(1280.), px(800.)));
    browser.update(cx, |b, cx| b.open_file(source.clone(), cx));
    until(cx, &browser, "different-password media", |b| auto_mounted(b, &source))?;
    cx.update(|window, app| browser.update(app, |b, cx| b.menu_action(BrowserAction::ExpandStego(source.clone()), window, cx)));
    until(cx, &browser, "outer password prompt", |b| b.unpack_prompt.is_some())?;
    click(cx, "archive-password-preset-1")?;
    ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.input.read(app).text() == "acgs")));
    cx.simulate_keystrokes("enter");
    until(cx, &browser, "different inner password prompt", |b| {
        b.unpack_prompt.as_ref().is_some_and(|p| {
            matches!(&p.target, PasswordTarget::Unpack(q)
            if q.layer == super::password_presets::Layer::Directory && q.name == "【PC】EUPHORIA.zip")
        })
    })?;
    println!("Different inner password correctly requested a second prompt");
    cx.simulate_keystrokes("escape");
    until(cx, &browser, "inner prompt cancelled", |b| b.unpack_prompt.is_none())?;
    ensure!(!output.exists(), "cancelled inner prompt published output");
    app.quit();
    Ok(())
}

#[test]
#[ignore = "requires VNAB_TEST_LOCKED_VIDEO, VNAB_TEST_LOCKED_FIXTURE, isolated settings/cache, the media DLL and 7-Zip"]
fn shows_real_locked_name_then_unlocks_and_saves_a_known_password_fixture() -> Result<()> {
    let real = PathBuf::from(std::env::var_os("VNAB_TEST_LOCKED_VIDEO").context("missing real locked sample")?);
    let synthetic = PathBuf::from(std::env::var_os("VNAB_TEST_LOCKED_FIXTURE").context("missing synthetic encrypted sample")?);
    std::env::var_os("VNAB_TEST_ISOLATED_SETTINGS").context("set VNAB_TEST_ISOLATED_SETTINGS only with an isolated APPDATA")?;
    let root = synthetic.parent().context("missing fixture folder")?.to_path_buf();
    let output = root.join(format!("saved-by-gui-{}.zip", std::process::id()));
    let extracted = root.join(format!("extracted-by-gui-{}", std::process::id()));
    let expected = std::fs::read(root.join("真实目标.zip"))?;
    let mut app = TestAppContext::single();
    app.update(|cx| {
        crate::input::bind_keys(cx);
        crate::app::bind_keys(cx);
    });
    let (browser, cx) = app.add_window_view(move |window, cx| Browser::new(vec![root], window, cx));
    cx.simulate_resize(size(px(1500.), px(900.)));
    browser.update(cx, |b, cx| {
        b.settings.audio_autoplay = false;
        b.open_file(real.clone(), cx);
    });
    let (real_name, real_lock) = if real.file_name().is_some_and(|n| n.to_string_lossy().starts_with("NDM6E")) {
        ("【PC】EUPHORIA.zip", "video-file-locked:【PC】EUPHORIA.zip")
    } else {
        ("【PC】euphoria高清版.rar", "video-file-locked:【PC】euphoria高清版.rar")
    };
    until(cx, &browser, "real locked archive shown", |b| {
        auto_mounted(b, &real) && b.columns.last().is_some_and(|c| c.items.iter().any(|i| i.name == real_name && crate::vfs::locked(&i.loc)))
    })?;
    ensure!(cx.debug_bounds(real_lock).is_some(), "real locked package did not show a lock icon");
    cx.update(|window, app| browser.update(app, |b, cx| b.menu_action(BrowserAction::ExpandStego(real.clone()), window, cx)));
    until(cx, &browser, "right-click directly requested the real member password", |b| b.unpack_prompt.is_some())?;
    ensure!(cx.debug_bounds("unpack-dialog").is_some());
    ensure!(
        cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| {
            matches!(&p.target, super::prompt::PasswordTarget::Unpack(q) if q.name == real_name &&
            q.destination == real.with_file_name(vnab_archive::archives::extraction_folder_name(real_name)))
        })),
        "wrong direct-extract filename or destination"
    );
    cx.simulate_keystrokes("escape");
    until(cx, &browser, "real password prompt dismissed without trying a password", |b| b.unpack_prompt.is_none() && auto_mounted(b, &real))?;
    println!("Bulk unpack of real media requested its known password without starting extraction");
    // Right-click a different file, without selecting it or opening its preview first.
    let direct_root = std::env::temp_dir().join(format!(
        "one-click-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
    ));
    std::fs::create_dir(&direct_root)?;
    let carrier = direct_root.join(synthetic.file_name().context("fixture filename missing")?);
    std::fs::copy(&synthetic, &carrier)?;
    let mut direct_output = direct_root.join("真实目标");
    cx.update(|window, app| browser.update(app, |b, cx| b.menu_action(BrowserAction::ExpandStego(carrier.clone()), window, cx)));
    until(cx, &browser, "direct password prompt for unselected media", |b| b.unpack_prompt.is_some())?;
    cx.simulate_keystrokes("enter");
    ensure!(cx.read(|app| browser.read(app).unpack_prompt.is_some()) && !direct_output.exists());
    let blank_book = std::env::var_os("VNAB_TEST_EMPTY_BOOK").is_some();
    let shipped_book = std::env::var_os("VNAB_TEST_SHIPPED_BOOK").is_some();
    if shipped_book {
        ensure!(!blank_book && std::env::var_os("VNAB_TEST_PSWBOOK").is_some(), "point VNAB_TEST_PSWBOOK at the shipped entries.json");
        click(cx, "archive-password-preset-0")?;
        for (index, label) in ["0d000721", "acgs", "game", "摸摸鱼ACG", "绮梦"].iter().enumerate() {
            if index != 0 {
                cx.simulate_keystrokes("down");
            }
            ensure!(
                cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.selected == Some(index) && p.input.read(app).text() == *label)),
                "shipped preset {index} did not fill its displayed name"
            );
        }
        // Selection highlights the value. Only submit the synthetic fixture's own password.
        cx.simulate_input("Fixture-Only-Password");
        ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.input.read(app).text() == "Fixture-Only-Password")));
    } else if blank_book {
        ensure!(std::env::var_os("VNAB_TEST_PSWBOOK").is_some(), "use an isolated fixture book");
        ensure!(cx.debug_bounds("archive-password-preset-0").is_some() && cx.debug_bounds("archive-password-preset-4").is_some());
        click(cx, "archive-password-preset-4")?;
        cx.simulate_keystrokes("enter");
        ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.selected == Some(4) && p.input.read(app).text().is_empty())));
        cx.simulate_input("Fixture-Only-Password");
        until(cx, &browser, "typed password on blank label", |b| b.unpack_prompt.is_some())?;
        click(cx, "save-password-label")?;
        ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.save_status == Some(true))));
        ensure!(!direct_output.exists(), "saving a label must not submit the password");
    } else if std::env::var_os("VNAB_TEST_PSWBOOK").is_some() {
        cx.simulate_keystrokes("down");
        ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.selected == Some(1))));
    } else {
        click(cx, "choose-unpack-path")?;
        direct_output = direct_root.join("custom-folder");
        cx.simulate_new_path_selection(|_| Some(direct_output.clone()));
        until(cx, &browser, "changed output folder", |b| {
            b.unpack_prompt.as_ref().is_some_and(|p| matches!(&p.target, super::prompt::PasswordTarget::Unpack(q) if q.destination == direct_output))
        })?;
        cx.simulate_input("Fixture-Only-Password");
    }
    cx.simulate_keystrokes("enter");
    until(cx, &browser, "Enter extracts directly without a second click", |b| b.unpack_prompt.is_none() && direct_output.join("proof.txt").is_file())?;
    ensure!(cx.read(|app| auto_mounted(browser.read(app), &real)), "unselected media replaced the active preview");
    println!("Right-click + Enter extracted the inner archive without visiting the file list");
    browser.update(cx, |b, cx| b.open_file(synthetic.clone(), cx));
    until(cx, &browser, "encrypted fixture auto-mounted", |b| auto_mounted(b, &synthetic))?;
    select_member(cx, &browser, "真实目标.zip")?;
    until(cx, &browser, "column password prompt", |b| b.unpack_prompt.is_some())?;
    cx.simulate_keystrokes("escape");
    until(cx, &browser, "cancelled column prompt", |b| b.unpack_prompt.is_none() && b.columns.last().is_some_and(|c| c.cancelled))?;
    browser.update(cx, |b, cx| b.select(b.columns.len() - 2, 0, cx));
    until(cx, &browser, "column password prompt after retry", |b| b.unpack_prompt.is_some())?;
    cx.simulate_keystrokes("enter");
    ensure!(cx.read(|app| browser.read(app).unpack_prompt.is_some()), "empty input submitted");
    if shipped_book {
        cx.simulate_input("Fixture-Only-Password");
    } else if blank_book {
        click(cx, "archive-password-preset-4")?;
        ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.input.read(app).text() == "Fixture-Only-Password")));
    } else if std::env::var_os("VNAB_TEST_PSWBOOK").is_some() {
        cx.simulate_keystrokes("down");
        ensure!(cx.read(|app| browser.read(app).unpack_prompt.as_ref().is_some_and(|p| p.selected == Some(1))));
    } else {
        cx.simulate_input("Fixture-Only-Password");
    }
    cx.simulate_keystrokes("enter");
    until(cx, &browser, "unlocked member column", |b| b.columns.last().is_some_and(|c| c.items.iter().any(|i| i.name == "proof.txt")))?;
    ensure!(cx.debug_bounds("archive-output-estimate").is_some());
    click(cx, "save-open-archive")?;
    let selection = output.clone();
    cx.simulate_new_path_selection(move |_| Some(selection));
    until(cx, &browser, "saved mounted ZIP", |b| output.is_file() && b.console.tasks.iter().all(|t| t.ended.is_some()))?;
    ensure!(cx.read(|app| browser.read(app).unpack_prompt.is_none()), "saving must not reopen the encrypted parent");
    ensure!(std::fs::read(&output)? == expected);
    click(cx, "extract-open-archive")?;
    let selection = extracted.clone();
    cx.simulate_new_path_selection(move |_| Some(selection));
    until(cx, &browser, "extracted mounted ZIP", |_| extracted.join("proof.txt").is_file())?;
    let proof = std::fs::read(extracted.join("proof.txt"))?;
    ensure!(!proof.is_empty() && proof == std::fs::read(direct_output.join("proof.txt"))?);
    select_member(cx, &browser, "proof.txt")?;
    until(cx, &browser, "read-only member preview", |b| b.preview.as_ref().is_some_and(|p| p.content.bytes.as_slice() == proof && p.content.edit.is_none()))?;
    println!("Main columns: cancelled, reopened, unlocked and previewed verified bytes");
    app.quit();
    Ok(())
}

fn select_member(cx: &mut VisualTestContext, browser: &Entity<Browser>, name: &str) -> Result<()> {
    let (depth, row) = cx
        .read(|app| {
            let cols = &browser.read(app).columns;
            let c = cols.last()?;
            let row = (0..c.view.len()).find(|&i| c.item(i).is_some_and(|it| it.name == name))?;
            Some((cols.len() - 1, row))
        })
        .with_context(|| format!("missing column member: {name}"))?;
    browser.update(cx, |b, cx| b.select(depth, row, cx));
    Ok(())
}

#[test]
#[ignore = "requires VNAB_TEST_VFS, isolated settings and 7-Zip"]
fn physical_archive_columns_open_folders_and_preview_bytes() -> Result<()> {
    std::env::var_os("VNAB_TEST_ISOLATED_SETTINGS").context("isolate settings")?;
    let root = PathBuf::from(std::env::var_os("VNAB_TEST_VFS").context("missing archive fixtures")?);
    let mut app = TestAppContext::single();
    let (browser, cx) = app.add_window_view(|window, cx| Browser::new(vec![root.clone()], window, cx));
    for name in ["sample.zip", "sample.7z", "sample.tar", "tree.zip"] {
        let path = root.join(name);
        browser.update(cx, |b, cx| b.open_file(path.clone(), cx));
        until(cx, &browser, "primary archive column", |b| {
            b.columns.last().is_some_and(|c| c.title == name && !c.loading && !c.items.is_empty() && c.game.is_none())
        })?;
        if name == "tree.zip" {
            select_member(cx, &browser, "目录")?;
            until(cx, &browser, "implicit directory", |b| b.columns.last().is_some_and(|c| c.title == "目录" && !c.items.is_empty()))?;
            select_member(cx, &browser, "nested.zip")?;
            until(cx, &browser, "nested ZIP", |b| b.columns.last().is_some_and(|c| c.title == "nested.zip" && !c.items.is_empty()))?;
        }
        select_member(cx, &browser, "proof.txt")?;
        let expected = std::fs::read(root.join("proof.txt"))?;
        until(cx, &browser, "physical archive preview", |b| {
            b.preview.as_ref().is_some_and(|p| crate::vfs::mounted(&p.loc) && p.content.bytes.as_slice() == expected && p.content.edit.is_none())
        })?;
        println!("{name}: column navigation and read-only preview match original");
        if name == "sample.zip" {
            let action = cx
                .read(|app| {
                    browser.read(app).columns.iter().enumerate().find_map(|(depth, col)| {
                        let item = col.selected_item()?;
                        (item.name == name).then(|| BrowserAction::PreviewOriginal { depth, item: item.clone() })
                    })
                })
                .context("archive selection lost")?;
            cx.update(|window, app| browser.update(app, |b, cx| b.menu_action(action, window, cx)));
            let bytes = std::fs::read(&path)?;
            until(cx, &browser, "original file preview", |b| {
                b.preview.as_ref().is_some_and(|p| matches!(&p.loc,Loc::Path(p) if p==&path) && p.content.bytes.as_slice() == bytes)
            })?;
        }
    }
    app.quit();
    Ok(())
}

#[test]
#[ignore = "requires isolated settings and local plain and embedded video fixtures"]
fn rapid_selection_keeps_only_the_last_probe() -> Result<()> {
    std::env::var_os("VNAB_TEST_ISOLATED_SETTINGS").context("isolate settings")?;
    let root = std::env::temp_dir().join(format!("probe-race-{}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    let plain = root.join("plain.mp4");
    let carrier = root.join("carrier.mp4");
    std::fs::copy(std::env::var_os("VNAB_TEST_PLAIN_VIDEO").context("plain")?, &plain)?;
    std::fs::copy(std::env::var_os("VNAB_TEST_LOCKED_FIXTURE").context("carrier")?, &carrier)?;
    let mut app = TestAppContext::single();
    let (browser, cx) = app.add_window_view(move |window, cx| Browser::new(vec![root], window, cx));
    browser.update(cx, |b, cx| {
        b.settings.audio_autoplay = false;
        b.open_file(plain.clone(), cx);
    });
    until(cx, &browser, "initial ordinary movie", |b| has_open_video(b, &plain))?;
    let (depth, a, b) = cx
        .read(|app| {
            let cols = &browser.read(app).columns;
            let c = cols.last()?;
            let find = |name: &str| (0..c.view.len()).find(|&i| c.item(i).is_some_and(|it| it.name == name));
            Some((cols.len() - 1, find("carrier.mp4")?, find("plain.mp4")?))
        })
        .context("missing media rows")?;
    browser.update(cx, |browser, cx| {
        browser.select(depth, a, cx);
        browser.select(depth, b, cx);
    });
    until(cx, &browser, "carrier -> ordinary", |s| s.columns.len() == depth + 1 && has_open_video(s, &plain))?;
    browser.update(cx, |browser, cx| {
        browser.select(depth, b, cx);
        browser.select(depth, a, cx);
    });
    until(cx, &browser, "ordinary -> carrier", |s| s.columns.len() == depth + 2 && auto_mounted(s, &carrier))?;
    ensure!(cx.debug_bounds("video-play").is_none() && cx.debug_bounds("video-file-list").is_none());
    app.quit();
    Ok(())
}
