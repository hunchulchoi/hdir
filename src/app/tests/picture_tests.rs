//! HDIR-183: picture files in the preview.

use super::*;
use crate::config::ImagePreview;
use crate::picture_term::{Painter, Protocol};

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

/// The cursor goes to the file that is being read ahead: its answer is shown
/// when it comes, and the second read of the same file is not waited for.
#[test]
fn a_neighbour_being_read_ahead_is_not_waited_for_twice() {
    use std::sync::Mutex;
    use std::sync::mpsc::channel;
    let (t, _cfg, mut app) = pictures_app("");
    fs::write(t.path().join("a.txt"), "a").unwrap();
    fs::write(t.path().join("b.txt"), "b").unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    app.preview.ahead_delay = Duration::ZERO;
    let (ahead_go, ahead_wait) = channel::<()>();
    let (shown_go, shown_wait) = channel::<()>();
    let gates = Mutex::new(vec![(shown_wait, "second"), (ahead_wait, "first")]);
    let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&begun);
    app.preview_runner = Arc::new(move |p: &std::path::Path| {
        if !p.ends_with("b.txt") {
            return Preview::Empty;
        }
        let gate = gates.lock().unwrap().pop();
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (wait, text) = gate.expect("two reads of b.txt at most");
        let _ = wait.recv_timeout(Duration::from_secs(20));
        Preview::Info(text.into())
    });
    let until = |app: &mut App, what: &str, done: &dyn Fn(&App) -> bool| {
        let start = Instant::now();
        while !done(app) {
            assert!(start.elapsed() < Duration::from_secs(10), "no {what}");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let reads = |n: usize| {
        let begun = Arc::clone(&begun);
        move |_: &App| begun.load(std::sync::atomic::Ordering::SeqCst) == n
    };
    quick_view(&mut app, "a.txt");
    until(&mut app, "read-ahead", &reads(1));
    cursor_to(&mut app, "b.txt");
    until(&mut app, "read of the shown file", &reads(2));
    ahead_go.send(()).unwrap();
    let first = Preview::Info("first".into());
    until(&mut app, "answer", &|a| a.preview_shown() == Some(&first));
    assert!(!app.preview_pending());
    // the second answer is not looked at any more
    shown_go.send(()).unwrap();
    for _ in 0..50 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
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

/// (the file's menu opens beside the cursor, in the other panel)
#[test]
fn a_menu_beside_the_picture_leaves_it() {
    let (_t, _cfg, mut app) = pixel_app();
    quick_view(&mut app, "big.png");
    draw_app(&mut app, 100, 30);
    let shown = app.picture_shown().expect("shown").clone();
    press(&mut app, KeyCode::Char('|'));
    let drawn = draw_app(&mut app, 100, 30).join("\n");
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
    assert!(painter.frame(app.picture_shown(), &buffer).is_empty());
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
