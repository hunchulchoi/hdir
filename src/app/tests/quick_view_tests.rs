//! HDIR-153: quick view

use super::*;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;

fn quick_app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.preview_debounce = Duration::ZERO;
    (t, app)
}

fn toggle(app: &mut App) {
    press_mods(app, KeyCode::Char('q'), CTRL);
}

/// The text of columns `from..to` of every row.
fn cols(app: &mut App, w: u16, h: u16, from: u16, to: u16) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| (from..to).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

fn left(app: &mut App) -> String {
    cols(app, 100, 20, 0, 50).join("\n")
}

fn right(app: &mut App) -> String {
    cols(app, 100, 20, 50, 100).join("\n")
}

#[test]
fn toggle_on_previews_the_cursor_file_in_the_inactive_panel_area() {
    let (t, mut app) = quick_app();
    fs::write(t.path().join("my 'q' 파일.txt"), "hello quick\n둘째 줄\n").unwrap();
    app.active_panel_mut().reload();
    cursor_to(&mut app, "my 'q' 파일.txt");
    assert_eq!(draw_text(&mut app, 100, 20).matches("bdir").count(), 2);
    toggle(&mut app);
    app.tick();
    assert!(app.preview_pending(), "computed on a worker, not inline");
    settle_preview(&mut app);
    let r = right(&mut app).replace(' ', "");
    assert!(r.contains("미리보기:my'q'파일.txt"), "{r}");
    assert!(r.contains("helloquick"), "{r}");
    assert!(r.contains("둘째줄"), "{r}");
    // the active panel keeps its listing, the other one is covered
    let l = left(&mut app);
    assert!(l.contains("bdir") && l.contains("adir"), "{l}");
    assert!(!right(&mut app).contains("bdir"));
    assert_eq!(app.active, 0);
}

#[test]
fn moving_the_cursor_updates_the_preview() {
    let (_t, mut app) = quick_app();
    let log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    toggle(&mut app);
    settle_preview(&mut app);
    assert!(right(&mut app).contains("content of f.txt"));
    cursor_to(&mut app, "bdir");
    press(&mut app, KeyCode::Up); // adir
    press(&mut app, KeyCode::Down); // bdir
    press(&mut app, KeyCode::Down); // f.txt
    press(&mut app, KeyCode::Up); // bdir
    settle_preview(&mut app);
    let r = right(&mut app);
    assert!(r.contains("content of bdir"), "{r}");
    assert!(!r.contains("content of f.txt"), "{r}");
    assert!(log.lock().unwrap().contains(&"bdir".to_string()));
}

#[test]
fn a_folder_shows_the_summary() {
    let (_t, mut app) = quick_app();
    cursor_to(&mut app, "adir");
    toggle(&mut app);
    settle_preview(&mut app);
    let r = right(&mut app).replace(' ', "");
    assert!(r.contains("폴더0개,파일1개"), "{r}");
    assert!(r.contains("총크기"), "{r}");
}

#[test]
fn toggle_off_restores_the_panel_exactly() {
    let (_t, mut app) = quick_app();
    let log = counting_runner(&mut app);
    // the other panel has its own cursor and selection
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::Char(' '));
    cursor_to(&mut app, "bdir");
    let want = (
        app.panels[1].cwd.clone(),
        app.panels[1].cursor,
        app.panels[1].selected.clone(),
    );
    assert!(!want.2.is_empty());
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "adir");
    toggle(&mut app);
    settle_preview(&mut app);
    assert!(!right(&mut app).contains("bdir"));
    toggle(&mut app);
    app.tick();
    assert!(!app.quick_view);
    assert_eq!(
        (
            app.panels[1].cwd.clone(),
            app.panels[1].cursor,
            app.panels[1].selected.clone()
        ),
        want
    );
    assert!(right(&mut app).contains("bdir"), "listing is back");
    assert!(app.preview_shown().is_none());
    let seen = log.lock().unwrap().len();
    for _ in 0..5 {
        cursor_to(&mut app, "f.txt");
        app.tick();
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(log.lock().unwrap().len(), seen, "no work once off");
}

#[test]
fn tab_keeps_quick_view_and_previews_for_the_new_active_panel() {
    let (_t, mut app) = quick_app();
    let _log = counting_runner(&mut app);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "adir");
    toggle(&mut app);
    settle_preview(&mut app);
    assert!(right(&mut app).contains("content of adir"));
    press(&mut app, KeyCode::Tab);
    assert!(app.quick_view);
    settle_preview(&mut app);
    // now the left half is the preview of the right panel's cursor
    let l = left(&mut app);
    assert!(l.contains("content of f.txt"), "{l}");
    let r = right(&mut app);
    assert!(r.contains("bdir") && !r.contains("content of"), "{r}");
}

#[test]
fn it_is_a_no_op_with_a_message_in_dev_mode() {
    let (_t, mut app) = quick_app();
    app.set_mode(Mode::Dev);
    toggle(&mut app);
    assert!(!app.quick_view);
    assert!(app.status.is_some());
    app.set_mode(Mode::Classic);
    toggle(&mut app);
    assert!(app.quick_view);
    // switching the layout drops it so Classic comes back as it was
    app.set_mode(Mode::Dev);
    app.set_mode(Mode::Classic);
    assert!(!app.quick_view);
}

#[test]
fn narrow_windows_fall_back_and_do_no_preview_work() {
    let (_t, mut app) = quick_app();
    let log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    toggle(&mut app);
    let rows = draw_text(&mut app, 50, 20);
    // the quick view has no room under 60; under 80 one panel shows
    // (HDIR-323)
    assert_eq!(rows.matches("bdir").count(), 1, "the list: {rows}");
    for _ in 0..5 {
        app.tick();
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(log.lock().unwrap().is_empty());
    // wide again: it works
    draw_text(&mut app, 100, 20);
    settle_preview(&mut app);
    assert!(right(&mut app).contains("content of f.txt"));
}

#[test]
fn esc_does_not_close_it_and_f3_still_opens_the_viewer() {
    let (_t, mut app) = quick_app();
    cursor_to(&mut app, "f.txt");
    toggle(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.quick_view);
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
}

fn ctrl_q(app: &mut App) {
    press_mods(app, KeyCode::Char('q'), KeyModifiers::CONTROL);
}

#[test]
fn the_path_bar_of_the_preview_half_names_the_preview() {
    let (_t, mut app) = quick_app();
    cursor_to(&mut app, "f.txt");
    ctrl_q(&mut app);
    settle_preview(&mut app);
    let rows = cols(&mut app, 100, 20, 0, 100);
    let packed = rows[1].replace(' ', "");
    assert_eq!(packed.matches("경로").count(), 1, "{packed}");
    assert!(packed.contains("빠른보기:f.txt"), "{packed}");
    // it is on the preview's half (the right one while the left is active)
    let right_half: String = cols(&mut app, 100, 20, 50, 100)[1].replace(' ', "");
    assert!(right_half.contains("빠른보기:f.txt"), "{right_half}");
    ctrl_q(&mut app);
    let rows = cols(&mut app, 100, 20, 0, 100);
    assert_eq!(rows[1].replace(' ', "").matches("경로").count(), 2);
}

#[test]
fn the_trash_view_shows_a_note_and_toggles_off_there() {
    let (_t, mut app, _f) = fixture_trash();
    app.preview_debounce = Duration::ZERO;
    app.panel_action(Action::TrashView);
    settle(&mut app);
    assert!(app.trash_views[0].is_some());
    ctrl_q(&mut app);
    assert!(app.quick_view, "toggled from the trash view");
    app.tick();
    let r = right(&mut app).replace(' ', "");
    assert!(r.contains("휴지통에서는미리보기가없음"), "{r}");
    assert!(!app.preview_pending());
    ctrl_q(&mut app);
    assert!(!app.quick_view);
}

#[test]
fn a_loading_panel_shows_loading_not_the_old_preview() {
    let (_t, mut app) = quick_app();
    let _log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    ctrl_q(&mut app);
    settle_preview(&mut app);
    assert!(right(&mut app).contains("content of f.txt"));
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    assert!(app.active_panel().loading.is_some());
    let r = right(&mut app);
    assert!(r.replace(' ', "").contains("읽는중…"), "{r}");
    assert!(!r.contains("content of"), "{r}");
}

#[test]
fn closing_the_viewer_on_the_same_file_does_not_read_it_again() {
    let (_t, mut app) = quick_app();
    let log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    ctrl_q(&mut app);
    settle_preview(&mut app);
    let reads = log.lock().unwrap().len();
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    for _ in 0..3 {
        app.tick();
        std::thread::sleep(Duration::from_millis(3));
    }
    press(&mut app, KeyCode::Char('q'));
    assert!(app.viewer.is_none());
    app.tick();
    settle_preview(&mut app);
    std::thread::sleep(Duration::from_millis(20));
    app.tick();
    assert!(right(&mut app).contains("content of f.txt"));
    assert_eq!(log.lock().unwrap().len(), reads, "no second read");
}

#[test]
fn dev_mode_keeps_the_old_preview_while_the_panel_loads() {
    let (_t, mut app) = quick_app();
    let _log = counting_runner(&mut app);
    app.set_mode(Mode::Dev);
    cursor_to(&mut app, "f.txt");
    app.tick();
    settle_preview(&mut app);
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    assert!(app.active_panel().loading.is_some());
    let rows = draw_text(&mut app, 100, 30);
    // the panel's own title says it is loading; the preview keeps its text
    assert!(rows.contains("content of f.txt"), "{rows}");
    assert!(rows.contains("미리보기: f.txt"), "{rows}");
}

#[test]
fn no_preview_request_goes_out_while_the_viewer_is_open() {
    let (t, mut app) = quick_app();
    fs::write(t.path().join("g.txt"), "g").unwrap();
    app.active_panel_mut().reload();
    let log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    ctrl_q(&mut app);
    settle_preview(&mut app);
    // an hour: a slow machine must not wait it out before F3
    app.preview_debounce = Duration::from_secs(3600);
    cursor_to(&mut app, "g.txt");
    app.tick(); // g.txt is wanted now, but waits out the debounce
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    app.preview_debounce = Duration::ZERO; // it is over now
    for _ in 0..3 {
        app.tick();
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(!log.lock().unwrap().contains(&"g.txt".to_string()));
    press(&mut app, KeyCode::Char('q'));
    settle_preview(&mut app);
    assert!(log.lock().unwrap().contains(&"g.txt".to_string()));
}

#[test]
fn help_and_the_menu_list_quick_view() {
    let (_t, mut app) = quick_app();
    app.open_help();
    let help = page_text(&app);
    assert!(
        help.contains("빠른 보기") && help.contains("Ctrl+Q"),
        "{help}"
    );
    app.screen = None;
    app.open_main_menu();
    let items = menu_items(&app);
    assert!(items[MENU_QUICK].contains("\\ z q"), "{items:?}");
    for _ in 0..MENU_QUICK {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.quick_view);
}
