//! HDIR-552: the paste key of the window in the text fields of hdir. The
//! clipboard is a stand-in in every test.

use super::job_window::{advance, fake_mono, tick_until};
use super::shell_tests::keys;
use super::*;
use std::sync::mpsc::channel;

/// Files in a panel, and a clipboard with `text`.
fn with(text: &'static str) -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.mono = fake_mono;
    app.clip_reader = Arc::new(move || Ok(text.into()));
    (t, app)
}

/// The paste key, and what comes of it.
#[track_caller]
fn paste(app: &mut App) {
    assert!(app.takes_clipboard(), "no field takes it");
    assert!(app.paste_from_clipboard());
    tick_until(app, "the clipboard", |a| a.clip_read.is_none());
}

fn asked(app: &App) -> &str {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => value,
        _ => panic!("no question for a text"),
    }
}

#[test]
fn a_question_for_a_name_takes_the_clipboard_and_a_line_end_answers_nothing() {
    let (t, mut app) = with("새 폴더\r\nb\n");
    assert!(!app.takes_clipboard(), "the files take no text");
    assert!(!app.paste_from_clipboard());
    app.panel_action(Action::Mkdir);
    keys(&mut app, "<>");
    press(&mut app, KeyCode::Left);
    paste(&mut app);
    assert_eq!(asked(&app), "<새 폴더 b>");
    assert!(!t.path().join("새 폴더 b").exists());
    // a question that wants a button takes none
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::Quit);
    assert!(app.dialog.is_some() && !app.takes_clipboard());
}

#[test]
fn the_command_line_and_the_filters_take_it_and_run_nothing() {
    let (_t, mut app) = with("a\nb\n");
    app.panel_action(Action::CommandLine);
    paste(&mut app);
    let line = app.cmdline.as_ref().expect("it is still open");
    assert_eq!(line.value, "a b");
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::Filter);
    let all = app.panels[0].entries.len();
    keys(&mut app, "*z");
    press(&mut app, KeyCode::Left);
    paste(&mut app);
    keys(&mut app, "c");
    assert_eq!(app.filter_input.as_ref().unwrap().value, "*a bcz");
    assert!(app.panels[0].entries.len() < all, "it filters");
    press(&mut app, KeyCode::Esc);
    // (a text that is in the name of no command)
    app.clip_reader = Arc::new(|| Ok("zzqq\nzz".into()));
    app.panel_action(Action::CommandPalette);
    paste(&mut app);
    assert!(app.palette.is_some());
    assert!(screen_text(&mut app).contains("zzqq zz"));
}

/// The menu's key, `y` and `q` are letters here.
#[test]
fn no_letter_of_it_is_a_command() {
    let (_t, mut app) = with("\\ x q\ty");
    app.panel_action(Action::Mkdir);
    paste(&mut app);
    assert_eq!(asked(&app), "\\ x q y");
    assert!(app.running && app.leader.is_none());
}

/// The first letter would open the menu of the list. A share begins so.
#[test]
fn a_backslash_at_the_start_narrows_the_drives_and_opens_no_menu() {
    let (_t, mut app) = with("\\\\nas\\x");
    app.panel_action(Action::Locations);
    paste(&mut app);
    assert!(app.leader.is_none());
    match &app.menu.as_ref().expect("the list is open").kind {
        MenuKind::Location { query, .. } => assert_eq!(query, "\\\\nas\\x"),
        _ => panic!("another menu"),
    }
}

/// Its filter takes Hangul as text, so also the window's paste.
#[test]
fn the_filter_of_the_env_comparison_takes_it() {
    let (_a, _b, mut app) = super::env_compare::opened();
    app.mono = fake_mono;
    app.clip_reader = Arc::new(|| Ok("한글\n".into()));
    assert!(!app.takes_clipboard(), "its list takes no text");
    press(&mut app, KeyCode::Char('/'));
    paste(&mut app);
    assert!(app.env_compare.as_ref().unwrap().typing());
    assert!(screen_text(&mut app).contains("한글"));
}

#[test]
fn a_late_clipboard_goes_into_no_other_field() {
    let (_t, mut app) = with("");
    let (go, wait) = channel::<()>();
    let wait = Mutex::new(wait);
    app.clip_reader = Arc::new(move || {
        let _ = wait.lock().unwrap().recv();
        Ok("LATE".into())
    });
    app.panel_action(Action::Mkdir);
    assert!(app.paste_from_clipboard());
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::CommandLine);
    go.send(()).unwrap();
    tick_until(&mut app, "the clipboard", |a| a.clip_read.is_none());
    assert_eq!(app.cmdline.as_ref().unwrap().value, "");
    // nor from one list into another
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::Locations);
    assert!(app.paste_from_clipboard());
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::CommandPalette);
    go.send(()).unwrap();
    tick_until(&mut app, "the clipboard", |a| a.clip_read.is_none());
    assert!(!screen_text(&mut app).contains("LATE"));
}

#[test]
fn a_text_that_is_too_long_is_refused_whole_and_said() {
    let (_t, mut app) = with("");
    app.clip_reader = Arc::new(|| Ok("가".repeat(4_001)));
    app.panel_action(Action::Mkdir);
    paste(&mut app);
    assert_eq!(asked(&app), "");
    assert!(app.status.as_deref().unwrap().contains("4000"));
    app.clip_reader = Arc::new(|| Ok("가".repeat(4_000)));
    paste(&mut app);
    assert_eq!(asked(&app).chars().count(), 4_000);
    // a list is looked through for each letter
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::Filter);
    paste(&mut app);
    assert_eq!(app.filter_input.as_ref().unwrap().value, "");
    app.clip_reader = Arc::new(|| Ok("가".repeat(255)));
    paste(&mut app);
    assert_eq!(
        app.filter_input.as_ref().unwrap().value.chars().count(),
        255
    );
}

/// A value may be as long as a key in one line. (The text is made up.)
#[test]
fn a_value_of_an_env_file_may_be_long_and_is_not_saved_by_its_line_end() {
    let (t, mut app) = super::env_window::setup_local_env(&[(".env", "A=1\n")]);
    app.mono = fake_mono;
    app.panel_action(Action::Env);
    super::env_window::settle_env(&mut app);
    press(&mut app, KeyCode::Char('e'));
    app.clip_reader = Arc::new(|| Ok("k".repeat(8_000) + "\n"));
    press(&mut app, KeyCode::Left);
    paste(&mut app);
    press(&mut app, KeyCode::Char('x'));
    let form = app.env_form.as_ref().expect("the form is open");
    assert_eq!(form.value, "k".repeat(8_000) + "x1");
    let disk = fs::read_to_string(t.path().join(".env")).unwrap();
    assert_eq!(disk, "A=1\n");
}

#[test]
fn the_commit_form_takes_lines_in_its_text_and_one_line_in_its_title() {
    let Some((_t, mut app)) = super::git_pane_writes::to_commit() else {
        return;
    };
    app.mono = fake_mono;
    app.clip_reader = Arc::new(|| Ok("하나\n\t둘\u{1b}\n".into()));
    super::git_pane_writes::form(&mut app);
    let draft = |app: &App| app.git_write.form.as_ref().unwrap().form.draft();
    paste(&mut app);
    assert_eq!(draft(&app).title, "하나  둘");
    press(&mut app, KeyCode::Tab);
    paste(&mut app);
    assert_eq!(draft(&app).body, "하나\n    둘\n");
    // on a button it is said, and an Enter right after presses nothing
    press(&mut app, KeyCode::Tab);
    paste(&mut app);
    let error = |app: &App| app.git_write.form.as_ref().unwrap().form.error.clone();
    assert!(error(&app).unwrap().contains("Tab"));
    press(&mut app, KeyCode::Enter);
    assert!(app.git_write.form.is_some() && !app.git_write.running());
    // more than the form holds: none of it
    advance(1000);
    app.clip_reader = Arc::new(|| Ok("x".repeat(64 * 1024)));
    press(&mut app, KeyCode::BackTab);
    paste(&mut app);
    assert!(error(&app).unwrap().contains("64 KiB"));
    assert_eq!(draft(&app).body, "하나\n    둘\n");
}
