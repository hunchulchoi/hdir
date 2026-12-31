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
    assert!(app.wants_paste() && app.takes_clipboard());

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

/// With `ssh -X` the clipboard is the user's own.
#[test]
fn a_forwarded_display_is_not_the_servers() {
    use crate::clipboard::{ClipEnv, Platform, is_the_servers, os_commands};
    let env = |ssh, x11| ClipEnv {
        ssh,
        tmux: false,
        os: os_commands(Platform::Linux, false, x11, |p| p == "xclip"),
        ..Default::default()
    };
    assert!(is_the_servers(&env(true, false), Platform::Linux));
    assert!(!is_the_servers(&env(true, true), Platform::Linux));
    assert!(!is_the_servers(&env(false, false), Platform::Linux));
    // in WSL the program of Windows is always there, and only copies
    let wsl = |x11| ClipEnv {
        ssh: true,
        os: os_commands(Platform::Linux, false, x11, |p| p != "wl-copy"),
        ..Default::default()
    };
    assert!(is_the_servers(&wsl(false), Platform::Linux));
    assert!(!is_the_servers(&wsl(true), Platform::Linux));
    // a Mac or Windows PC always has one of its own
    assert!(is_the_servers(&env(true, true), Platform::Mac));
    assert!(is_the_servers(&env(true, true), Platform::Windows));
}

#[test]
fn a_theme_can_be_pasted_onto_the_list_of_themes() {
    let (_t, _cfg, mut app) = app();
    app.open_theme_menu();
    // the list shows the theme under its cursor
    press(&mut app, KeyCode::Down);
    assert_ne!(app.theme.name, "mdir");
    assert!(app.wants_paste() && app.takes_clipboard());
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

/// `text` as the keys of a paste: read together, and only the first of them
/// could be somebody's own.
fn keys(app: &mut App, text: &str) {
    for (i, c) in text.chars().enumerate() {
        app.burst = i > 0;
        let code = match c {
            '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            c => KeyCode::Char(c),
        };
        app.handle_event(Event::Key(KeyEvent::from(code)));
    }
    app.burst = false;
}

type Place = (PathBuf, usize, usize);

fn place(app: &App) -> Place {
    let p = app.active_panel();
    (p.cwd.clone(), p.cursor, app.active)
}

/// Windows gives a paste as keys. None of them may do anything else.
#[test]
fn a_paste_that_comes_as_keys_is_taken_when_it_is_over() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    let before = place(&app);
    let (head, tail) = NIGHT.split_at(NIGHT.find(",\n\t\"fore").unwrap());
    keys(&mut app, head);
    // a slow line stops in the middle
    advance(4_500);
    app.tick();
    assert!(app.task.is_none(), "half a theme was tried");
    keys(&mut app, tail.trim_end());
    // the last bracket has come, but the Enter behind it may follow
    advance(200);
    app.tick();
    assert!(app.task.is_none());
    let text = window(&mut app);
    let n = NIGHT.trim_end().chars().count();
    assert!(text.contains(&format!("받은 글자: {n}")), "{text}");
    advance(150);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
    // it comes late: the window is still there to take it
    let text = window(&mut app);
    assert!(text.contains("테마를 가져왔습니다"), "{text}");
    assert!(!text.contains("Yes"), "{text}");
    advance(900);
    keys(&mut app, "\n\n");
    app.tick();
    assert!(is_open(&app));
    advance(900);
    app.tick();
    assert!(is_open(&app));
    advance(200);
    app.tick();
    assert!(!is_open(&app));
    assert_eq!(place(&app), before);
    assert!(app.status.clone().unwrap().contains("테마 가져옴"));
}

/// An Enter of the text would choose a theme of the list, and the keys
/// behind it would be pressed on the panel.
#[test]
fn a_paste_of_keys_onto_the_list_of_themes_goes_to_the_window() {
    for (white, chosen) in [("", "mdir"), ("\t  ", "mdir"), ("\n\n  ", "mdir-red")] {
        let (_t, _cfg, mut app) = app();
        app.open_theme_menu();
        press(&mut app, KeyCode::Down);
        let before = place(&app);
        keys(&mut app, &format!("{white}{NIGHT}"));
        assert!(app.menu.is_none() && is_open(&app), "{white:?}");
        assert_eq!(app.settings.config.theme.name_for(app.mode), chosen);
        advance(400);
        finish(&mut app);
        assert_eq!(app.theme.name, "밤 하늘", "{white:?}");
        assert_eq!(place(&app), before);
    }
}

/// The Enter comes alone, and the rest after the screen was drawn.
#[test]
fn a_paste_onto_the_list_that_comes_in_two_waves_goes_to_the_window() {
    let (_t, _cfg, mut app) = app();
    app.open_theme_menu();
    let before = place(&app);
    keys(&mut app, "\n");
    assert!(app.menu.is_none());
    app.drawing_took(Duration::from_millis(200));
    advance(260);
    keys(&mut app, " \n");
    advance(80);
    keys(&mut app, NIGHT);
    assert!(is_open(&app));
    advance(400);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
    assert_eq!(place(&app), before);
}

/// A theme is chosen by hand: no window opens. An Enter that is held does
/// not go on to the panel, and the next key is the panel's.
#[test]
fn a_key_after_a_chosen_theme_opens_no_window() {
    let (_t, _cfg, mut app) = app();
    let choose = |app: &mut App| {
        app.open_theme_menu();
        press(app, KeyCode::Down);
        press(app, KeyCode::Enter);
    };
    let cursor = |app: &App| app.active_panel().cursor;
    // a quick key, one that was read with others, a bracket typed later
    for (wait, burst) in [(0, false), (30, true)] {
        choose(&mut app);
        advance(wait);
        let was = cursor(&app);
        app.burst = burst;
        press(&mut app, KeyCode::Down);
        app.burst = false;
        assert!(app.dialog.is_none());
        assert_ne!(cursor(&app), was);
        press(&mut app, KeyCode::Up);
    }
    choose(&mut app);
    advance(150);
    press(&mut app, KeyCode::Char('{'));
    assert!(app.dialog.is_none());
    // on a folder: an Enter goes into it
    choose(&mut app);
    advance(150);
    cursor_to(&mut app, "adir");
    let before = place(&app);
    choose(&mut app);
    for _ in 0..20 {
        advance(40);
        press(&mut app, KeyCode::Enter);
    }
    assert_eq!(place(&app), before);
    assert!(app.dialog.is_none());
    advance(200);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(place(&app).0, before.0.join("adir"));
}

/// An Esc among the keys is a part of the text; one by hand closes.
#[test]
fn an_esc_inside_a_paste_does_not_close_the_window() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    let before = place(&app);
    keys(&mut app, "{\"name\"");
    // (as it comes from the terminal: soon after the others)
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Esc)));
    keys(&mut app, ":\n");
    assert!(is_open(&app));
    assert_eq!(place(&app), before);
    advance(500);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Esc)));
    assert!(app.dialog.is_none());
}

/// A scheme out of a list, with its comma; two without their list are no
/// theme, and that is said.
#[test]
fn what_stands_behind_the_last_bracket_is_not_lost() {
    let (_t, _cfg, mut app) = app();
    let one = NIGHT.trim_end();
    for pasted in [false, true] {
        import(&mut app);
        let two = format!("{one},\n{one}\n");
        match pasted {
            true => _ = app.handle_event(Event::Paste(two)),
            false => keys(&mut app, &two),
        }
        advance(400);
        finish(&mut app);
        let shown = window(&mut app);
        assert!(shown.contains("테마 JSON이 아님"), "{shown}");
        assert_eq!(app.theme.name, "mdir");
        app.dialog = None;
    }
    import(&mut app);
    keys(&mut app, &format!("{one},\n"));
    advance(2_100);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
}

/// The box about Korean input would take the first key.
#[test]
fn the_window_opens_without_the_box_about_korean_input() {
    let (_t, _cfg, mut app) = app();
    press(&mut app, KeyCode::Char('ㅂ'));
    assert!(app.hangul_notice.is_some());
    import(&mut app);
    keys(&mut app, NIGHT);
    advance(400);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
}

/// A bracket in the middle, or in a name, is not the end of the text.
#[test]
fn a_pause_behind_an_inner_bracket_does_not_end_the_text() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    let odd = r##"{"name":"a \"}]\" b","background":"#101010","foreground":"#EEEEEE"}"##;
    let list = format!("[{odd},{NIGHT}]");
    for at in [list.find("}]").unwrap() + 2, list.find(",{").unwrap()] {
        app.open_theme_paste(None);
        keys(&mut app, &list[..at]);
        advance(1_000);
        app.tick();
        assert!(app.task.is_none(), "{}", &list[..at]);
        keys(&mut app, &list[at..]);
        advance(400);
        finish(&mut app);
        assert_eq!(app.theme.name, "a \"}]\" b");
        assert_eq!(app.settings.user_themes.len(), 2);
        app.dialog = None;
    }
}

#[test]
fn keys_that_are_no_theme_say_so_and_the_next_paste_begins_anew() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    // no bracket at all, one that is never closed, a whole text that is none
    for (text, wait) in [("q}x", 2_100), ("{\"a\"", 5_100), ("{\"a\":1}\n", 400)] {
        keys(&mut app, text);
        advance(wait);
        finish(&mut app);
        let shown = window(&mut app);
        assert!(shown.contains("테마 JSON이 아님"), "{text}: {shown}");
        // once: it is not tried again and again
        advance(20_000);
        app.tick();
        assert!(app.task.is_none(), "{text}");
    }
    keys(&mut app, NIGHT);
    advance(400);
    finish(&mut app);
    assert_eq!(app.theme.name, "밤 하늘");
}

/// The window was closed while the import ran: it does not come back.
#[test]
fn esc_during_the_import_is_the_last_word() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    app.handle_event(Event::Paste("no theme".into()));
    assert!(app.task.is_some());
    press(&mut app, KeyCode::Esc);
    settle_task(&mut app);
    assert!(app.dialog.is_none());
}

/// A second paste while the first is being written is not lost.
#[test]
fn a_paste_during_the_import_is_imported_after_it() {
    let (_t, _cfg, mut app) = app();
    import(&mut app);
    app.handle_event(Event::Paste(NIGHT.into()));
    assert!(app.task.is_some());
    app.handle_event(Event::Paste(NIGHT.replace("밤 하늘", "낮")));
    // (the tick that ends the first begins the second)
    settle_task(&mut app);
    let names = |app: &App| -> Vec<String> {
        let themes = app.settings.user_themes.iter();
        themes.map(|t| t.name.clone()).collect()
    };
    let mut both = names(&app);
    both.sort();
    assert_eq!(both, ["낮", "밤 하늘"]);
    assert_eq!(app.theme.name, "낮");
    assert!(!is_open(&app));
}

#[test]
fn what_is_too_much_is_counted_but_not_kept() {
    let mut paste = super::super::theme_paste_glue::ThemePaste::default();
    let now = Instant::now();
    let much = crate::clipboard::MAX_READ + 1_000;
    for _ in 0..much {
        paste.key('[', now);
    }
    assert_eq!(paste.kept(), (crate::clipboard::MAX_READ + 1, much));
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
    // AltGr is reported as both: a character
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    press_mods(&mut app, KeyCode::Char('{'), altgr);
    let text = window(&mut app);
    assert!(text.contains("받은 글자: 1"), "{text}");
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
    // (the words are the system's)
    let why = fs::create_dir_all(cfg.path().join("themes")).unwrap_err();
    let why: String = why.to_string().chars().take(20).collect();
    assert!(text.contains(&why), "{why}: {text}");
}

#[test]
fn without_a_config_folder_the_window_says_so() {
    let (_t, _cfg, mut app) = app();
    app.clip_env.ssh = true;
    app.config_dir = None;
    app.import_theme_from_clipboard();
    app.handle_event(Event::Paste(NIGHT.into()));
    let text = window(&mut app);
    assert!(text.contains("설정 디렉터리를 알 수 없음"), "{text}");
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
