//! HDIR-183: picture files in the preview.

use super::*;
use crate::config::ImagePreview;
use crate::picture_term::{Painter, Protocol};
use crate::viewer::Content;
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
    assert!(s.image_preview == ImagePreview::On && s.warnings.is_empty());
    let s = load("image_preview = false\n");
    assert!(
        s.image_preview == ImagePreview::Off && s.warnings.is_empty(),
        "{:?}",
        s.warnings
    );
    let s = load("image_preview = true\n");
    assert!(s.image_preview == ImagePreview::On && s.warnings.is_empty());
    let s = load("image_preview = \"blocks\"\n");
    assert!(
        s.image_preview == ImagePreview::Blocks && s.warnings.is_empty(),
        "{:?}",
        s.warnings
    );
    let s = load("image_preview = \"no\"\n");
    assert!(s.image_preview == ImagePreview::On);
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

fn pixels_of(app: &App) -> Option<crate::picture::Pixels> {
    match app.preview_shown() {
        Some(Preview::Picture(p)) => p.pixels.clone(),
        _ => None,
    }
}

/// [`pictures_app`] on a terminal that shows pixels, with a picture big enough
/// that a dialog in the middle lies on it.
fn pixel_app() -> (TempDir, TempDir, App) {
    let (t, cfg, mut app) = pictures_app("");
    let big = image::RgbaImage::from_fn(120, 120, |x, y| image::Rgba([x as u8, y as u8, 9, 255]));
    big.save(t.path().join("big.png")).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    app.show_pixels(Some(Protocol::Kitty));
    (t, cfg, app)
}

#[test]
fn a_frame_names_the_area_of_a_whole_picture_with_its_payload() {
    let (_t, _cfg, mut app) = pixel_app();
    quick_view(&mut app, "big.png");
    let rows = draw_app(&mut app, 100, 30);
    let shown = app.picture_shown().expect("shown").clone();
    assert!(shown.picture.pixels.is_some());
    assert!(
        shown.area.x >= 50 && shown.area.width > 10,
        "{:?}",
        shown.area
    );
    let first: String = rows[usize::from(shown.area.y)]
        .chars()
        .skip(usize::from(shown.area.x))
        .take(usize::from(shown.area.width))
        .collect();
    assert!(first.chars().all(|c| c == '▀'), "{first}");
    // the same frame again: the same picture at the same place
    draw_app(&mut app, 100, 30);
    assert_eq!(app.picture_shown(), Some(&shown));
}

#[test]
fn a_window_over_the_picture_takes_it_away_and_closing_brings_it_back() {
    let (_t, _cfg, mut app) = pixel_app();
    quick_view(&mut app, "big.png");
    draw_app(&mut app, 100, 30);
    let shown = app.picture_shown().expect("shown").clone();
    // the delete question, over a part of the picture
    press(&mut app, KeyCode::F(8));
    let covered = draw_app(&mut app, 100, 30).join("\n");
    assert!(app.dialog.is_some() && covered.contains('▀'), "{covered}");
    assert_eq!(app.picture_shown(), None, "{covered}");
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, 100, 30);
    assert_eq!(app.picture_shown(), Some(&shown));
}

/// (the file's menu opens beside the cursor; it is as wide as the reason why
/// nothing is copied beside a quick view, so the screen is a wide one)
#[test]
fn a_menu_beside_the_picture_leaves_it() {
    let (_t, _cfg, mut app) = pixel_app();
    quick_view(&mut app, "big.png");
    draw_app(&mut app, 160, 30);
    let shown = app.picture_shown().expect("shown").clone();
    press(&mut app, KeyCode::Char('|'));
    let drawn = draw_app(&mut app, 160, 30).join("\n");
    assert!(app.menu.is_some(), "{drawn}");
    assert_eq!(app.picture_shown(), Some(&shown), "{drawn}");
}

#[test]
fn a_reload_to_blocks_and_back_drops_and_makes_the_payload() {
    let (_t, cfg, mut app) = pixel_app();
    quick_view(&mut app, "big.png");
    assert!(pixels_of(&app).is_some());
    reload(&mut app, &cfg, "image_preview = \"blocks\"\n");
    assert!(is_picture(&app) && pixels_of(&app).is_none());
    reload(&mut app, &cfg, "image_preview = true\n");
    assert!(pixels_of(&app).is_some());
    reload(&mut app, &cfg, "image_preview = false\n");
    assert!(is_binary(&app));
    draw_app(&mut app, 100, 30);
    assert!(app.picture_shown().is_none());
}

#[test]
fn without_a_pixel_terminal_no_payload_is_made() {
    let (_t, _cfg, mut app) = pictures_app("");
    quick_view(&mut app, "그림 it's.png");
    assert!(is_picture(&app) && pixels_of(&app).is_none());
    // and a painter has nothing to write
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buffer = t.backend().buffer().clone();
    let mut painter = Painter::new(Protocol::Kitty, 7);
    assert!(
        painter
            .frame(app.picture_shown(), &buffer, Instant::now())
            .is_empty()
    );
}

#[test]
fn the_cell_size_shapes_the_picture() {
    let (_t, _cfg, mut app) = pixel_app();
    quick_view(&mut app, "big.png");
    draw_app(&mut app, 100, 60);
    let tall = app.picture_shown().expect("shown").area;
    app.set_cell_size((1, 1));
    draw_app(&mut app, 100, 60);
    let square = app.picture_shown().expect("shown").area;
    assert_eq!(tall.width, square.width);
    assert_eq!(square.height, square.width, "{tall:?} {square:?}");
    assert!(tall.height < square.height);
}

// ---- the F3 viewer ----

fn f3(app: &mut App, name: &str) {
    cursor_to(app, name);
    press(app, KeyCode::F(3));
    let start = Instant::now();
    while app
        .viewer
        .as_ref()
        .is_some_and(|v| v.content == Content::Loading)
    {
        assert!(start.elapsed() < Duration::from_secs(30), "no viewer load");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn viewed(app: &App) -> &Content {
    &app.viewer.as_ref().expect("viewer").content
}

fn message(app: &App) -> String {
    match viewed(app) {
        Content::Message(m) => m.clone(),
        other => panic!("not a message: {other:?}"),
    }
}

#[test]
fn f3_shows_the_line_and_a_big_picture_under_it() {
    let (_t, _cfg, mut app) = pixel_app();
    f3(&mut app, "big.png");
    let Content::Picture(p) = viewed(&app) else {
        panic!("{:?}", viewed(&app));
    };
    let line = p.line();
    assert_eq!(p.pixels.as_ref().map(|p| p.protocol), Some(Protocol::Kitty));
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows[0].contains("big.png"), "{}", rows[0]);
    assert!(rows[1].contains(&line), "{}", rows[1]);
    let area = app.picture_shown().expect("shown").area;
    assert!(area.y >= 2 && area.bottom() <= 29, "{area:?}");
    // 120×120 in 100×27 cells of 1×2: held by the height
    assert_eq!((area.width, area.height), (54, 27), "{area:?}");
    assert!(rows[usize::from(area.y)].contains('▀'));
    press(&mut app, KeyCode::Esc);
    draw_app(&mut app, 100, 30);
    assert!(app.viewer.is_none() && app.picture_shown().is_none());
}

#[test]
fn f3_follows_the_setting() {
    for (config, picture, real) in [
        ("image_preview = false\n", false, false),
        ("image_preview = \"blocks\"\n", true, false),
        ("", true, true),
    ] {
        let (_t, _cfg, mut app) = pictures_app(config);
        app.show_pixels(Some(Protocol::Kitty));
        f3(&mut app, "그림 it's.png");
        draw_app(&mut app, 100, 30);
        match viewed(&app) {
            Content::Picture(p) => {
                assert!(picture, "{config}");
                assert_eq!(p.pixels.is_some(), real, "{config}");
            }
            _ => assert!(!picture && message(&app).contains("PNG"), "{config}"),
        }
        assert_eq!(app.picture_shown().is_some(), real, "{config}");
    }
}

#[test]
fn f3_says_a_broken_picture_cannot_be_read() {
    let (t, _cfg, mut app) = pictures_app("");
    fs::write(t.path().join("bad.png"), &png_bytes()[..20]).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    f3(&mut app, "bad.png");
    let want = crate::picture::note(
        crate::picture::Format::Png,
        20,
        crate::picture::Refused::Unreadable,
    );
    assert_eq!(message(&app), want);
}

#[test]
fn f3_never_decodes_a_secret_env_picture() {
    let (_t, _cfg, mut app) = pictures_app("");
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    app.viewer_loader = Arc::new(move |p: &std::path::Path| {
        seen.lock()
            .unwrap()
            .push(crate::picture::wanted().is_some());
        preview::preview_path_with(p, preview::Limits::VIEWER)
    });
    f3(&mut app, ".env.png");
    assert!(
        matches!(viewed(&app), Content::Message(_)),
        "{:?}",
        viewed(&app)
    );
    f3_again(&mut app, "그림 it's.png");
    assert!(matches!(viewed(&app), Content::Picture(_)));
    assert_eq!(*asked.lock().unwrap(), [false, true]);
    // turned on while such a picture is open (mask_env was off): hidden again
    let (_t, _cfg, mut app) = pictures_app("mask_env = false\n");
    f3(&mut app, ".env.png");
    assert!(matches!(viewed(&app), Content::Picture(_)));
    app.viewer.as_mut().unwrap().set_mask_env(true);
    let drawn = draw_app(&mut app, 100, 30).join("\n");
    assert!(!drawn.contains('▀'), "{drawn}");
    assert!(app.picture_shown().is_none());
}

fn f3_again(app: &mut App, name: &str) {
    press(app, KeyCode::Esc);
    f3(app, name);
}

/// The flag each load of the viewer watches, the load held until `go`.
type Held = Arc<std::sync::Mutex<Vec<Arc<std::sync::atomic::AtomicBool>>>>;

fn hold_viewer(app: &mut App) -> (std::sync::mpsc::Sender<()>, Held) {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let flags: Held = Arc::default();
    let kept = Arc::clone(&flags);
    app.viewer_loader = Arc::new(move |_: &std::path::Path| {
        kept.lock()
            .unwrap()
            .push(crate::picture::wanted().expect("a picture is wanted"));
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
        Preview::Empty
    });
    (go, flags)
}

fn loads(flags: &Held, n: usize) -> Vec<bool> {
    let start = Instant::now();
    while flags.lock().unwrap().len() < n {
        assert!(start.elapsed() < Duration::from_secs(10), "no load");
        std::thread::sleep(Duration::from_millis(2));
    }
    let set = |f: &Arc<std::sync::atomic::AtomicBool>| f.load(std::sync::atomic::Ordering::SeqCst);
    flags.lock().unwrap().iter().map(set).collect()
}

#[test]
fn closing_the_viewer_while_it_decodes_drops_the_picture() {
    let (_t, _cfg, mut app) = pictures_app("");
    let (go, flags) = hold_viewer(&mut app);
    cursor_to(&mut app, "그림 it's.png");
    press(&mut app, KeyCode::F(3));
    assert_eq!(loads(&flags, 1), [false]);
    press(&mut app, KeyCode::Esc);
    assert_eq!(loads(&flags, 1), [true]);
    drop(go);
}

/// A load that another takes the place of is dropped; one that waits behind
/// the bundled README is not.
#[test]
fn only_an_abandoned_viewer_load_is_dropped() {
    let (t, _cfg, mut app) = pictures_app("");
    let (go, flags) = hold_viewer(&mut app);
    let path = t.path().join("그림 it's.png");
    app.view_path(path.clone());
    assert_eq!(loads(&flags, 1), [false]);
    app.open_bundled_readme();
    assert_eq!(loads(&flags, 1), [false]);
    press(&mut app, KeyCode::Esc);
    assert_eq!(loads(&flags, 1), [false]);
    app.view_path(path);
    drop(go);
    assert_eq!(loads(&flags, 2), [true, false]);
}

/// `hdir-gui` keeps a picture at its window's size, and three times as many
/// bytes of previews.
#[test]
fn in_a_window_the_picture_is_kept_bigger() {
    let (t, _cfg, mut app) = pictures_app("");
    let img = image::RgbaImage::from_pixel(2000, 1000, image::Rgba([0, 0, 255, 255]));
    img.save(t.path().join("wide.png")).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    let size = |app: &App| match viewed(app) {
        Content::Picture(p) => (p.thumb_width, p.thumb_height, p.pixels.is_some()),
        other => panic!("{other:?}"),
    };
    f3(&mut app, "wide.png");
    assert_eq!(size(&app), (640, 320, false));
    press(&mut app, KeyCode::Esc);
    app.show_in_window();
    f3(&mut app, "wide.png");
    assert_eq!(size(&app), (1280, 640, false));
    press(&mut app, KeyCode::Esc);
    quick_view(&mut app, "wide.png");
    let Some(Preview::Picture(p)) = app.preview_shown().cloned() else {
        panic!("{:?}", app.preview_shown());
    };
    assert_eq!(p.thumb_width, 1280);
    // over the terminal's 16 MiB, under the window's 48 MiB
    for n in 0..6 {
        let key = preview_sched::CacheKey::new(
            t.path().join(n.to_string()),
            1,
            Some(std::time::SystemTime::UNIX_EPOCH),
        )
        .unwrap();
        app.preview.cache.put(key, Preview::Picture(Arc::clone(&p)));
        assert!(app.preview.cache.len() > n);
    }
    assert!(app.preview.cache.bytes() > preview_sched::CACHE_BYTES);
}

/// The viewer on `big.png` under `config`, on a terminal that shows pixels.
/// (With `mask_env` on, any reload reads the viewer's file again.)
fn viewing(config: &str) -> (TempDir, TempDir, App) {
    let (t, cfg, mut app) = pixel_app();
    reload(&mut app, &cfg, &format!("mask_env = false\n{config}"));
    f3(&mut app, "big.png");
    (t, cfg, app)
}

fn reload_viewing(app: &mut App, cfg: &TempDir, config: &str) {
    reload(app, cfg, &format!("mask_env = false\n{config}"));
    tick_until(app, "viewer load", &|a| {
        a.viewer
            .as_ref()
            .is_some_and(|v| v.content != Content::Loading)
    });
}

fn viewed_pixels(app: &App) -> Option<bool> {
    match viewed(app) {
        Content::Picture(p) => Some(p.pixels.is_some()),
        _ => None,
    }
}

#[test]
fn turning_pictures_off_takes_the_open_viewers_picture() {
    let (_t, cfg, mut app) = viewing("");
    assert_eq!(viewed_pixels(&app), Some(true));
    reload_viewing(&mut app, &cfg, "image_preview = false\n");
    assert!(message(&app).contains("PNG"));
}

#[test]
fn turning_pictures_on_shows_them_in_the_open_viewer() {
    let (_t, cfg, mut app) = viewing("image_preview = false\n");
    assert_eq!(viewed_pixels(&app), None);
    reload_viewing(&mut app, &cfg, "image_preview = true\n");
    assert_eq!(viewed_pixels(&app), Some(true));
}

#[test]
fn leaving_blocks_gives_the_open_viewer_its_pixels() {
    let (_t, cfg, mut app) = viewing("image_preview = \"blocks\"\n");
    assert_eq!(viewed_pixels(&app), Some(false));
    reload_viewing(&mut app, &cfg, "image_preview = true\n");
    assert_eq!(viewed_pixels(&app), Some(true));
}
