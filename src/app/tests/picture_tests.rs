//! HDIR-183: picture files in the preview.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn pictures_app(config: &str) -> (TempDir, TempDir, App) {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("그림 it's.png"), png_bytes()).unwrap();
    fs::write(t.path().join(".env.png"), png_bytes()).unwrap();
    let cfg = config_with(config);
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    app.preview_debounce = Duration::ZERO;
    app.panels[0].show_hidden = true;
    app.reload_panel(0, None);
    settle(&mut app);
    (t, cfg, app)
}

fn quick_view(app: &mut App, name: &str) {
    cursor_to(app, name);
    press_mods(app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(app);
}

fn reload(app: &mut App, cfg: &TempDir, text: &str) {
    fs::write(cfg.path().join("config.toml"), text).unwrap();
    app.reload_config();
    let start = Instant::now();
    while app.task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "no settings");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle_preview(app);
}

fn is_picture(app: &App) -> bool {
    matches!(app.preview_shown(), Some(Preview::Picture(_)))
}

fn is_binary(app: &App) -> bool {
    matches!(app.preview_shown(), Some(Preview::Binary { .. }))
}

#[test]
fn quick_view_shows_a_picture_through_the_worker() {
    let (_t, _cfg, mut app) = pictures_app("");
    cursor_to(&mut app, "그림 it's.png");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    app.tick();
    assert!(app.preview_pending(), "decoded on a worker, not inline");
    settle_preview(&mut app);
    assert!(is_picture(&app), "{:?}", app.preview_shown());
    let rows = draw_app(&mut app, 100, 30).join("\n");
    assert!(rows.contains("PNG · 8×8") && rows.contains('▀'), "{rows}");
}

#[test]
fn the_setting_is_read_and_a_wrong_value_warns() {
    let load = |text| crate::config::load_settings(Some(config_with(text).path()));
    let s = load("");
    assert!(s.image_preview && s.warnings.is_empty());
    let s = load("image_preview = false\n");
    assert!(
        !s.image_preview && s.warnings.is_empty(),
        "{:?}",
        s.warnings
    );
    let s = load("image_preview = \"no\"\n");
    assert!(s.image_preview);
    assert!(
        s.warnings.iter().any(|w| w.contains("image_preview")),
        "{:?}",
        s.warnings
    );
}

#[test]
fn with_the_setting_off_a_picture_is_as_before() {
    let (_t, _cfg, mut app) = pictures_app("image_preview = false\n");
    quick_view(&mut app, "그림 it's.png");
    assert!(is_binary(&app), "{:?}", app.preview_shown());
}

#[test]
fn a_reload_takes_effect_at_once_both_ways() {
    let (_t, cfg, mut app) = pictures_app("");
    quick_view(&mut app, "그림 it's.png");
    assert!(is_picture(&app));
    reload(&mut app, &cfg, "image_preview = false\n");
    assert!(is_binary(&app), "{:?}", app.preview_shown());
    reload(&mut app, &cfg, "image_preview = true\n");
    assert!(is_picture(&app), "{:?}", app.preview_shown());
}

#[test]
fn a_picture_under_a_secret_env_name_is_not_decoded() {
    let (_t, cfg, mut app) = pictures_app("");
    quick_view(&mut app, ".env.png");
    // not even decoded
    assert!(is_binary(&app), "{:?}", app.preview_shown());
    reload(&mut app, &cfg, "mask_env = false\n");
    assert!(is_picture(&app), "{:?}", app.preview_shown());
}

#[test]
fn the_file_above_and_below_are_read_ahead_as_pictures() {
    let (t, _cfg, mut app) = pictures_app("");
    fs::write(t.path().join("a.png"), png_bytes()).unwrap();
    fs::write(t.path().join("b.png"), png_bytes()).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    app.preview.ahead_delay = Duration::ZERO;
    quick_view(&mut app, "a.png");
    let start = Instant::now();
    while app.preview.cache.len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(30), "no read-ahead");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.preview_runner = Arc::new(|_: &std::path::Path| Preview::Empty);
    cursor_to(&mut app, "b.png");
    settle_preview(&mut app);
    assert!(is_picture(&app), "{:?}", app.preview_shown());
}

#[cfg(unix)]
#[test]
fn a_hook_goes_first() {
    let (_t, _cfg, mut app) =
        pictures_app("[[preview]]\next = [\"png\"]\ncmd = \"echo from-the-hook\"\n");
    quick_view(&mut app, "그림 it's.png");
    assert!(
        matches!(app.preview_shown(), Some(Preview::Styled { .. })),
        "{:?}",
        app.preview_shown()
    );
}

#[test]
fn a_picture_inside_an_archive_is_as_before() {
    let t = tempfile::tempdir().unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(t.path().join("a.zip")).unwrap());
    zip.start_file("in.png", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, &png_bytes()).unwrap();
    zip.finish().unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    quick_view(&mut app, "in.png");
    assert!(is_binary(&app), "{:?}", app.preview_shown());
}

#[test]
fn a_picture_that_is_not_downloaded_is_not_opened() {
    let (_t, _cfg, mut app) = pictures_app("");
    app.away = Arc::new(|_| true);
    quick_view(&mut app, "그림 it's.png");
    assert_eq!(
        app.preview_shown(),
        Some(&Preview::Info(crate::cloud::not_downloaded_note(false)))
    );
}

fn tick_until(app: &mut App, what: &str, done: &dyn Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(start.elapsed() < Duration::from_secs(10), "no {what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn ticks(app: &mut App, n: usize) {
    for _ in 0..n {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Real pictures `a.png` and `b.png`, the cursor's preview of `a.png` shown
/// and nothing read ahead yet; counts the reads of `b.png`.
fn before_read_ahead() -> (TempDir, TempDir, App, Arc<AtomicUsize>) {
    let (t, cfg, mut app) = pictures_app("");
    fs::write(t.path().join("a.png"), png_bytes()).unwrap();
    fs::write(t.path().join("b.png"), png_bytes()).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    app.preview.ahead_delay = Duration::MAX;
    // no deadline passes while a test looks on
    app.preview.stuck_after = Duration::from_secs(600);
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    let read = Arc::clone(&app.preview_runner);
    app.preview_runner = Arc::new(move |p: &std::path::Path| {
        if p.ends_with("b.png") {
            count.fetch_add(1, Ordering::SeqCst);
        }
        read(p)
    });
    quick_view(&mut app, "a.png");
    assert!(is_picture(&app));
    (t, cfg, app, reads)
}

/// The read-ahead of `b.png` begins (and waits, while the decoders are held).
fn read_ahead_b(app: &mut App, reads: &Arc<AtomicUsize>) {
    app.preview.ahead_delay = Duration::ZERO;
    let reads = Arc::clone(reads);
    tick_until(app, "read-ahead", &move |_| {
        reads.load(Ordering::SeqCst) == 1
    });
}

/// The cursor goes to the picture that is being read ahead: it is waited for,
/// not decoded again.
#[test]
fn a_picture_being_read_ahead_is_decoded_once() {
    let (_t, _cfg, mut app, reads) = before_read_ahead();
    let held = crate::picture::hold();
    read_ahead_b(&mut app, &reads);
    cursor_to(&mut app, "b.png");
    ticks(&mut app, 5);
    assert_eq!(app.preview.workers.running(), 0, "no second read");
    assert!(app.preview_pending());
    drop(held);
    settle_preview(&mut app);
    assert!(is_picture(&app), "{:?}", app.preview_shown());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_read_ahead_the_cursor_went_away_from_ends_in_the_line() {
    let (_t, _cfg, mut app, reads) = before_read_ahead();
    let held = crate::picture::hold();
    read_ahead_b(&mut app, &reads);
    assert!(app.preview.preloader.busy(Instant::now()));
    cursor_to(&mut app, "그림 it's.png");
    // while the decoders are still taken
    tick_until(&mut app, "end of the read-ahead", &|a| {
        !a.preview.preloader.busy(Instant::now())
    });
    drop(held);
    settle_preview(&mut app);
}

/// A reload of the folder drops the read-ahead: the file is read ahead again.
#[test]
fn a_dropped_read_ahead_is_tried_again_after_a_refresh() {
    let (_t, _cfg, mut app, reads) = before_read_ahead();
    let held = crate::picture::hold();
    read_ahead_b(&mut app, &reads);
    app.preview_refresh();
    let again = Arc::clone(&reads);
    tick_until(&mut app, "second read-ahead", &move |_| {
        again.load(Ordering::SeqCst) == 2
    });
    drop(held);
    tick_until(&mut app, "cached neighbour", &|a| {
        a.preview.cache.len() >= 2
    });
}

/// A read-ahead past its deadline is not waited for; and when it answers
/// first after all, that is shown and the second read is not waited for.
#[test]
fn a_hung_read_ahead_is_not_waited_for_past_its_deadline() {
    use std::sync::Mutex;
    use std::sync::mpsc::channel;
    let (t, _cfg, mut app) = pictures_app("");
    fs::write(t.path().join("a.txt"), "a").unwrap();
    fs::write(t.path().join("b.txt"), "b").unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    app.preview.ahead_delay = Duration::ZERO;
    app.preview.stuck_after = Duration::from_secs(600);
    let (ahead_go, ahead_wait) = channel::<()>();
    let (shown_go, shown_wait) = channel::<()>();
    let gates = Mutex::new(vec![(shown_wait, "second"), (ahead_wait, "first")]);
    let begun = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&begun);
    app.preview_runner = Arc::new(move |p: &std::path::Path| {
        if !p.ends_with("b.txt") {
            return Preview::Empty;
        }
        let gate = gates.lock().unwrap().pop();
        count.fetch_add(1, Ordering::SeqCst);
        let (wait, text) = gate.expect("two reads of b.txt at most");
        let _ = wait.recv_timeout(Duration::from_secs(20));
        Preview::Info(text.into())
    });
    let reads = |n: usize| {
        let begun = Arc::clone(&begun);
        move |_: &App| begun.load(Ordering::SeqCst) == n
    };
    quick_view(&mut app, "a.txt");
    tick_until(&mut app, "read-ahead", &reads(1));
    cursor_to(&mut app, "b.txt");
    ticks(&mut app, 5);
    assert_eq!(app.preview.workers.running(), 0, "waited for");
    app.preview.clock_ahead += app.preview.stuck_after;
    tick_until(&mut app, "read of the shown file", &reads(2));
    ahead_go.send(()).unwrap();
    let first = Preview::Info("first".into());
    tick_until(&mut app, "answer", &|a| a.preview_shown() == Some(&first));
    assert!(!app.preview_pending());
    // the second answer is not looked at any more
    shown_go.send(()).unwrap();
    ticks(&mut app, 50);
    assert_eq!(app.preview_shown(), Some(&first));
}
