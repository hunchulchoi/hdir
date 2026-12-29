//! HDIR-507: a theme is pasted where hdir cannot read the clipboard.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::i18n::{Lang, with_lang};

const NIGHT: &str = "{\n\t\"name\": \"밤 하늘\",\n\t\"background\": \"#101020\",\n\t\"foreground\": \"#EEEEEE\"\n}\n";

fn app() -> (TempDir, TempDir, App) {
    let (t, cfg, mut app) = app_with_dir("");
    app.mono = fake_mono;
    app.clipboard_read = |_| Err("no tool: install xclip".into());
    (t, cfg, app)
}

fn import(app: &mut App) {
    app.import_theme_from_clipboard();
    settle_task(app);
}

fn window(app: &mut App) -> String {
    draw_text(app, 100, 30)
}

fn is_open(app: &App) -> bool {
    app.theme_paste_is_open()
}

/// Let what came be imported.
fn finish(app: &mut App) {
    app.tick();
    settle_task(app);
}

#[test]
fn a_clipboard_that_cannot_be_read_opens_the_window_to_paste_into() {
    let (_t, cfg, mut app) = app();
    assert!(!app.wants_paste());
    import(&mut app);
    let text = window(&mut app);
    assert!(text.contains("테마 붙여넣기"), "{text}");
    assert!(text.contains("클립보드를 읽지 못함"), "{text}");
    // (who can paste needs no tool)
    assert!(!text.contains("xclip"), "{text}");
    assert_eq!(app.status, None);
    assert!(app.wants_paste());

    app.handle_event(Event::Paste(NIGHT.into()));
    settle_task(&mut app);
    assert!(!is_open(&app));
    assert_eq!(app.theme.name, "밤 하늘");
    assert_eq!(app.settings.config.theme.classic, "밤 하늘");
    let status = app.status.clone().unwrap();
    assert!(status.contains("테마 가져옴"), "{status}");
    let files: Vec<_> = fs::read_dir(cfg.path().join("themes")).unwrap().collect();
    assert_eq!(files.len(), 1);
    assert!(!app.wants_paste());
}

#[test]
fn over_ssh_the_servers_clipboard_is_not_asked() {
    let (_t, _cfg, mut app) = app();
    app.clip_env.ssh = true;
    app.clipboard_read = |_| panic!("the server's clipboard was read");
    app.import_theme_from_clipboard();
    assert!(app.task.is_none());
    assert!(is_open(&app));
    let text = window(&mut app);
    assert!(text.contains("Cmd+V"), "{text}");
}

#[test]
fn a_theme_can_be_pasted_onto_the_list_of_themes() {
    let (_t, _cfg, mut app) = app();
    app.open_theme_menu();
    // the list shows the theme under its cursor
    press(&mut app, KeyCode::Down);
    assert_ne!(app.theme.name, "mdir");
    assert!(app.wants_paste());
    app.handle_event(Event::Paste("no theme".into()));
    assert!(app.menu.is_none());
    settle_task(&mut app);
    // the reason, and another try
    let text = window(&mut app);
    assert!(text.contains("테마 JSON이 아님"), "{text}");
    assert_eq!(app.theme.name, "mdir");
    app.handle_event(Event::Paste(NIGHT.into()));
    settle_task(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
    assert!(app.menu.is_none() && !is_open(&app));
}

/// Windows gives a paste as keys. None of them may do anything else.
#[test]
fn a_paste_that_comes_as_keys_is_taken_when_it_is_over() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    let (cwd, cursor) = (app.active_panel().cwd.clone(), app.active_panel().cursor);
    let mut typed = String::new();
    for c in NIGHT.chars() {
        let code = match c {
            '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            c => KeyCode::Char(c),
        };
        app.handle_event(Event::Key(KeyEvent::from(code)));
        typed.push(c);
        // a slow line stops in the middle
        if typed.ends_with("#101020") {
            advance(1_500);
            app.tick();
            assert!(app.task.is_none(), "half a theme was tried");
        }
    }
    // the last brackets have come, but the Enter behind them may follow
    advance(200);
    app.tick();
    assert!(app.task.is_none());
    let text = window(&mut app);
    let n = NIGHT.chars().count();
    assert!(text.contains(&format!("받은 글자: {n}")), "{text}");
    advance(150);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
    assert!(!is_open(&app));
    let here = (app.active_panel().cwd.clone(), app.active_panel().cursor);
    assert_eq!(here, (cwd, cursor));
}

#[test]
fn keys_that_are_no_theme_say_so_and_the_next_paste_begins_anew() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    for c in "q}x".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    advance(2_100);
    finish(&mut app);
    let text = window(&mut app);
    assert!(text.contains("테마 JSON이 아님"), "{text}");
    assert!(!text.contains("받은 글자"), "{text}");
    // once: it is not tried again and again
    advance(5_000);
    app.tick();
    assert!(app.task.is_none());
    for c in NIGHT.chars().filter(|c| !c.is_whitespace()) {
        press(&mut app, KeyCode::Char(c));
    }
    advance(400);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤하늘");
}

#[test]
fn esc_closes_the_window_and_nothing_is_changed() {
    let (_t, cfg, mut app) = app();
    import(&mut app);
    for c in "{\"name\":\"x\"}".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Esc);
    assert!(!is_open(&app));
    advance(3_000);
    finish(&mut app);
    assert!(app.task.is_none() && app.dialog.is_none());
    assert_eq!(app.theme.name, "mdir");
    assert!(!cfg.path().join("themes").exists());
    assert!(app.running);
}

#[test]
fn ctrl_v_that_reaches_hdir_is_explained() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    press_mods(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
    let text = window(&mut app);
    assert!(text.contains("Ctrl+V가 붙여넣기가 아님"), "{text}");
    assert!(!text.contains("받은 글자"), "{text}");
}

/// The right button of the terminal pastes only while hdir has no mouse.
#[test]
fn the_terminal_has_its_mouse_back_while_the_window_is_open() {
    let (_t, _cfg, mut app) = app();
    assert!(app.wants_mouse());
    import(&mut app);
    assert!(!app.wants_mouse());
    press(&mut app, KeyCode::Esc);
    assert!(app.wants_mouse());
}

#[test]
fn hangul_typed_into_the_window_is_text() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    assert!(app.takes_text());
    press(&mut app, KeyCode::Char('밤'));
    let text = window(&mut app);
    assert!(is_open(&app) && text.contains("받은 글자: 1"), "{text}");
}

/// A paste that cannot be written down says so where it was pasted.
#[test]
fn a_theme_that_cannot_be_saved_is_told_in_the_window() {
    let (_t, cfg, mut app) = app();
    // a file stands where the folder has to be
    fs::write(cfg.path().join("themes"), "x").unwrap();
    app.clip_env.ssh = true;
    app.import_theme_from_clipboard();
    app.handle_event(Event::Paste(NIGHT.into()));
    settle_task(&mut app);
    assert!(is_open(&app));
    assert_eq!(app.theme.name, "mdir");
    assert_eq!(fs::read_to_string(cfg.path().join("themes")).unwrap(), "x");
    let text = window(&mut app);
    assert!(!text.contains("받은 글자"), "{text}");
}

#[test]
fn a_text_that_is_too_large_is_refused() {
    let (_t, _cfg, mut app) = app();
    app.clip_env.ssh = true;
    app.import_theme_from_clipboard();
    // (a letter of three bytes across the limit)
    app.handle_event(Event::Paste("밤".repeat(crate::clipboard::MAX_READ / 2)));
    settle_task(&mut app);
    let text = window(&mut app);
    assert!(text.contains("1 MiB"), "{text}");
}

/// What was opened meanwhile is not covered, and the reason is on the line.
#[test]
fn the_window_does_not_open_over_another_one() {
    let (_t, _cfg, mut app) = app();
    app.import_theme_from_clipboard();
    app.open_theme_menu();
    settle_task(&mut app);
    assert!(!is_open(&app) && app.menu.is_some());
    let status = app.status.clone().unwrap();
    assert!(status.contains("클립보드를 읽지 못함"), "{status}");
}

#[test]
fn the_window_is_readable_in_a_small_terminal_and_in_english() {
    let (_t, _cfg, mut app) = app();
    app.clip_env.ssh = true;
    app.import_theme_from_clipboard();
    let text = draw_text(&mut app, 44, 16);
    assert!(text.contains("Get theme"), "{text}");
    assert!(text.contains("닫기 (Esc)"), "{text}");
    app.dialog = None;
    with_lang(Lang::En, || {
        app.import_theme_from_clipboard();
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("Paste the copied theme here."), "{text}");
    });
}
