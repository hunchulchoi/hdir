use super::*;

/// Left folder: `.., adir, a b.txt, 한글 파일.txt, it's.txt`; right folder:
/// `.., sub, other.txt`.
fn cmp_app() -> (TempDir, TempDir, App) {
    let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::create_dir(l.path().join("adir")).unwrap();
    fs::write(l.path().join("a b.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(l.path().join("한글 파일.txt"), "하나\n둘\n").unwrap();
    fs::write(l.path().join("it's.txt"), "x\n").unwrap();
    fs::create_dir(r.path().join("sub")).unwrap();
    fs::write(r.path().join("other.txt"), "one\n2\nthree\n").unwrap();
    let app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
    (l, r, app)
}

fn ctrl_k(app: &mut App) {
    press_mods(app, KeyCode::Char('k'), KeyModifiers::CONTROL);
}

fn select(app: &mut App, names: &[&str]) {
    for n in names {
        cursor_to(app, n);
        press(app, KeyCode::Char(' '));
    }
}

fn settle(app: &mut App) {
    let start = Instant::now();
    while app.compare.as_ref().is_some_and(|c| c.running()) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "compare timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn exactly_two_selected_files_are_compared_in_listing_order() {
    let (_l, _r, mut app) = cmp_app();
    // selected in reverse order: the listing decides left and right
    select(&mut app, &["한글 파일.txt", "a b.txt"]);
    ctrl_k(&mut app);
    settle(&mut app);
    let c = app.compare.as_ref().expect("opened");
    assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
    assert_eq!(c.right, app.panels[0].cwd.join("한글 파일.txt"));
    assert!(matches!(
        c.state,
        crate::compare_view::State::Done(crate::diff::Outcome::Lines(_))
    ));
}

#[test]
fn without_two_selected_the_cursor_files_of_both_panels_are_compared() {
    let (_l, _r, mut app) = cmp_app();
    pick_pair(&mut app);
    ctrl_k(&mut app);
    settle(&mut app);
    let c = app.compare.as_ref().expect("opened");
    assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
    assert_eq!(c.right, app.panels[1].cwd.join("other.txt"));
    let crate::compare_view::State::Done(crate::diff::Outcome::Lines(d)) = &c.state else {
        panic!("{:?}", c.state);
    };
    assert_eq!(d.hunks, [1]);
}

#[test]
fn the_left_panels_file_stays_on_the_left_when_the_right_panel_is_active() {
    let (_l, _r, mut app) = cmp_app();
    cursor_to(&mut app, "a b.txt");
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "other.txt");
    alt_k(&mut app);
    let c = app.compare.as_ref().expect("Alt+K opens it too");
    assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
    assert_eq!(c.right, app.panels[1].cwd.join("other.txt"));
}

/// Cursor on `a b.txt` (left) and `other.txt` (right); left active.
fn pick_pair(app: &mut App) {
    cursor_to(app, "a b.txt");
    press(app, KeyCode::Tab);
    cursor_to(app, "other.txt");
    press(app, KeyCode::Tab);
}

fn alt_k(app: &mut App) {
    press_mods(app, KeyCode::Char('k'), KeyModifiers::ALT);
}

#[test]
fn one_or_three_selected_files_fall_back_to_the_cursor_files() {
    let (_l, _r, mut app) = cmp_app();
    select(&mut app, &["it's.txt"]);
    cursor_to(&mut app, "a b.txt");
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "other.txt");
    press(&mut app, KeyCode::Tab);
    ctrl_k(&mut app);
    let c = app.compare.as_ref().expect("opened");
    assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
    assert_eq!(c.right, app.panels[1].cwd.join("other.txt"));
}

#[test]
fn a_folder_or_the_parent_entry_is_a_message_not_a_view() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = cmp_app();
    cursor_to(&mut app, "adir");
    ctrl_k(&mut app);
    assert!(app.compare.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("Only regular files can be compared")
    );
    app.status = None;
    cursor_to(&mut app, "..");
    ctrl_k(&mut app);
    assert!(app.compare.is_none() && app.status.is_some());
    // the other panel's cursor on a folder
    app.status = None;
    cursor_to(&mut app, "a b.txt");
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "sub");
    press(&mut app, KeyCode::Tab);
    ctrl_k(&mut app);
    assert!(app.compare.is_none() && app.status.is_some());
    // two selected, one a folder
    app.status = None;
    select(&mut app, &["adir", "a b.txt"]);
    ctrl_k(&mut app);
    assert!(app.compare.is_none() && app.status.is_some());
}

#[test]
fn a_stale_selection_is_a_message_not_a_silent_fallback() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = cmp_app();
    pick_pair(&mut app);
    select(&mut app, &["a b.txt"]);
    app.panels[0].selected.insert("gone.txt".into());
    ctrl_k(&mut app);
    assert!(app.compare.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|m| m.contains("no longer listed")),
        "{:?}",
        app.status
    );
}

#[test]
fn a_selected_parent_entry_gets_the_regular_files_message() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = cmp_app();
    select(&mut app, &["a b.txt"]);
    app.panels[0].selected.insert("..".into());
    ctrl_k(&mut app);
    assert!(app.compare.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("Only regular files can be compared")
    );
}

#[test]
fn closing_stops_the_worker_and_a_new_compare_stops_the_old_one() {
    let (_l, _r, mut app) = cmp_app();
    pick_pair(&mut app);
    ctrl_k(&mut app);
    let first = app.compare.as_ref().unwrap().cancel_flag();
    press(&mut app, KeyCode::Esc);
    assert!(first.load(std::sync::atomic::Ordering::Relaxed));
    ctrl_k(&mut app);
    let second = app.compare.as_ref().unwrap().cancel_flag();
    assert!(!second.load(std::sync::atomic::Ordering::Relaxed));
    app.compare = None;
    assert!(second.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn page_keys_move_by_the_drawn_body_height() {
    let (l, r, mut app) = cmp_app();
    let old: String = (1..=60).map(|i| format!("l{i}\n")).collect();
    fs::write(l.path().join("a b.txt"), &old).unwrap();
    fs::write(r.path().join("other.txt"), old.replace("l30\n", "X\n")).unwrap();
    pick_pair(&mut app);
    ctrl_k(&mut app);
    settle(&mut app);
    let _ = draw_text(&mut app, 100, 12); // 9 body rows
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.compare.as_ref().unwrap().scroll, 8);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.compare.as_ref().unwrap().scroll, 0);
}

#[test]
fn esc_and_q_close_it_even_while_the_diff_runs() {
    let (_l, _r, mut app) = cmp_app();
    pick_pair(&mut app);
    ctrl_k(&mut app);
    assert!(app.compare.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.compare.is_none());
    ctrl_k(&mut app);
    settle(&mut app);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.compare.is_none());
    ctrl_k(&mut app);
    press(&mut app, KeyCode::F(10));
    assert!(app.compare.is_none(), "F10 closes the view, not the app");
    assert!(app.running);
    app.tick(); // the late result is ignored
}

#[test]
fn n_p_e_and_the_scroll_keys_drive_the_view() {
    let (l, r, mut app) = cmp_app();
    let old: String = (1..=30).map(|i| format!("l{i}\n")).collect();
    let new = old.replace("l5\n", "X\n").replace("l25\n", "Y\n");
    fs::write(l.path().join("a b.txt"), old).unwrap();
    fs::write(r.path().join("other.txt"), new).unwrap();
    cursor_to(&mut app, "a b.txt");
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "other.txt");
    press(&mut app, KeyCode::Tab);
    ctrl_k(&mut app);
    settle(&mut app);
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.compare.as_ref().unwrap().scroll, 4);
    press(&mut app, KeyCode::F(7));
    assert_eq!(app.compare.as_ref().unwrap().scroll, 24);
    press_mods(&mut app, KeyCode::F(7), KeyModifiers::SHIFT);
    assert_eq!(app.compare.as_ref().unwrap().scroll, 4);
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(app.compare.as_ref().unwrap().scroll, 4, "no block before");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.compare.as_ref().unwrap().scroll, 1);
    press(&mut app, KeyCode::End);
    assert_eq!(app.compare.as_ref().unwrap().scroll, 29);
    press(&mut app, KeyCode::PageUp);
    assert!(app.compare.as_ref().unwrap().scroll < 29);
    press(&mut app, KeyCode::Char('e'));
    assert!(app.compare.as_ref().unwrap().hide_equal);
    // other keys do not reach the panels behind
    press(&mut app, KeyCode::Char('z'));
    assert!(app.compare.is_some());
    assert_eq!(app.panels[0].selected.len(), 0);
}

#[test]
fn it_draws_full_screen_and_the_menu_and_help_list_it() {
    crate::i18n::set_lang(crate::i18n::Lang::En);
    let (_l, _r, mut app) = cmp_app();
    pick_pair(&mut app);
    ctrl_k(&mut app);
    settle(&mut app);
    let text = draw_text(&mut app, 100, 12);
    assert!(text.contains("1 difference"), "{text}");
    assert!(
        text.contains("a b.txt") && text.contains("other.txt"),
        "{text}"
    );
    assert!(text.contains("two") && text.contains("│ 1 one"), "{text}");
    press(&mut app, KeyCode::Esc);
    app.open_main_menu();
    assert_eq!(menu_items(&app).len(), MENU_SUBSHELL + 1);
    assert!(menu_items(&app)[MENU_COMPARE].contains("\\ x c"));
    for _ in 0..MENU_COMPARE {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.compare.is_some(), "the F9 menu item opens it");
    press(&mut app, KeyCode::Esc);
    let help =
        crate::help_table::to_lines(&crate::screen::help_sections(&app.settings.keymap)).join("\n");
    assert!(
        help.contains("Ctrl+K") && help.contains("Compare files"),
        "{help}"
    );
    assert!(help.contains("Next difference"), "{help}");
}
