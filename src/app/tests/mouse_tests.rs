//! HDIR-158: the mouse in the window (docs/mouse.md).

use super::job_window::{advance, fake_mono};
use super::*;
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

const W: u16 = 100;
const H: u16 = 20;
/// The first row of the lists in the Classic screen.
const TOP: u16 = 3;
const LEFT: u16 = 5;
const RIGHT: u16 = 60;

/// Left: the fixture folder (.., adir, bdir, f.txt). Right: `adir`.
fn two_folders() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.go_local_dir(1, t.path().join("adir"));
    settle(&mut app);
    app.mono = fake_mono;
    draw_app(&mut app, W, H);
    (t, app)
}

fn send(app: &mut App, kind: MouseEventKind, col: u16, row: u16, modifiers: KeyModifiers) -> bool {
    let changed = app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column: col,
        row,
        modifiers,
    }));
    draw_app(app, W, H);
    changed
}

fn click(app: &mut App, col: u16, row: u16) -> bool {
    let left = MouseEventKind::Down(MouseButton::Left);
    send(app, left, col, row, KeyModifiers::NONE)
}

fn row_of(app: &App, side: usize, name: &str) -> u16 {
    let p = &app.panels[side];
    let at = p.entries.iter().position(|e| e.name == name).unwrap();
    TOP + u16::try_from(at - p.scroll).unwrap()
}

/// The left panel is still in the first folder.
fn at_home(app: &App) -> bool {
    app.panels[0].entries.iter().any(|e| e.name == "f.txt")
}

fn name_at_cursor(app: &App, side: usize) -> &str {
    &app.panels[side].current().unwrap().name
}

#[test]
fn a_click_puts_the_cursor_there_and_its_panel_is_the_active_one() {
    let (_t, mut app) = two_folders();
    let row = row_of(&app, 0, "f.txt");
    assert!(click(&mut app, LEFT, row));
    assert_eq!((app.active, name_at_cursor(&app, 0)), (0, "f.txt"));
    let row = row_of(&app, 1, "inner.txt");
    click(&mut app, RIGHT, row);
    assert_eq!((app.active, name_at_cursor(&app, 1)), (1, "inner.txt"));
    assert_eq!(name_at_cursor(&app, 0), "f.txt", "the other one stays");
    // below the last entry, and on the path: only the panel
    click(&mut app, LEFT, TOP + 12);
    assert_eq!((app.active, name_at_cursor(&app, 0)), (0, "f.txt"));
    click(&mut app, RIGHT, 1);
    assert_eq!((app.active, name_at_cursor(&app, 1)), (1, "inner.txt"));
    // what is neither
    assert!(!click(&mut app, LEFT, H - 1));
    assert_eq!(app.active, 1);
}

#[test]
fn a_second_click_soon_after_is_enter() {
    let (_t, mut app) = two_folders();
    let row = row_of(&app, 0, "bdir");
    click(&mut app, LEFT, row);
    advance(401);
    click(&mut app, LEFT, row);
    settle(&mut app);
    assert!(at_home(&app), "too late");
    advance(399);
    click(&mut app, LEFT, row);
    settle(&mut app);
    assert!(app.panels[0].cwd.ends_with("bdir"));
    // a third one is a first one again
    advance(10);
    click(&mut app, LEFT, TOP);
    settle(&mut app);
    assert!(app.panels[0].cwd.ends_with("bdir"));
}

#[test]
fn a_second_click_on_another_entry_opens_nothing() {
    let (t, mut app) = two_folders();
    let row = row_of(&app, 0, "adir");
    click(&mut app, LEFT, row);
    click(&mut app, LEFT, row + 1);
    // the list changed under the pointer
    std::fs::create_dir(t.path().join("aaa")).unwrap();
    app.panels[0].reload();
    draw_app(&mut app, W, H);
    click(&mut app, LEFT, row + 1);
    settle(&mut app);
    assert!(at_home(&app));
    assert_eq!(name_at_cursor(&app, 0), "adir");
}

#[test]
fn the_right_button_or_ctrl_selects_and_stays_on_the_row() {
    let (_t, mut app) = two_folders();
    let row = row_of(&app, 0, "bdir");
    let right = MouseEventKind::Down(MouseButton::Right);
    let left = MouseEventKind::Down(MouseButton::Left);
    app.active = 1;
    send(&mut app, right, LEFT, row, KeyModifiers::NONE);
    assert_eq!((app.active, name_at_cursor(&app, 0)), (0, "bdir"));
    assert!(app.panels[0].selected.contains(OsStr::new("bdir")));
    send(&mut app, left, LEFT, row, KeyModifiers::CONTROL);
    assert!(app.panels[0].selected.is_empty());
    assert_eq!(name_at_cursor(&app, 0), "bdir");
    // `..` is nothing to select
    send(&mut app, right, LEFT, TOP, KeyModifiers::NONE);
    assert!(app.panels[0].selected.is_empty());
}

#[test]
fn the_wheel_moves_the_list_under_the_pointer_and_no_more_than_it_must_the_cursor() {
    let (t, mut app) = two_folders();
    for i in 0..60 {
        std::fs::write(t.path().join(format!("n{i:02}")), "").unwrap();
    }
    app.panels[0].reload();
    app.active = 1;
    draw_app(&mut app, W, H);
    let (up, down) = (MouseEventKind::ScrollUp, MouseEventKind::ScrollDown);
    app.panels[0].cursor = 4;
    for _ in 0..3 {
        assert!(send(&mut app, down, LEFT, 8, KeyModifiers::NONE));
    }
    assert_eq!((app.panels[0].scroll, app.panels[0].cursor), (3, 4));
    assert_eq!(app.active, 1, "looking is not going there");
    for _ in 0..5 {
        send(&mut app, down, LEFT, 8, KeyModifiers::NONE);
    }
    assert_eq!((app.panels[0].scroll, app.panels[0].cursor), (8, 8));
    for _ in 0..200 {
        send(&mut app, down, LEFT, 8, KeyModifiers::NONE);
    }
    let rows = panel_rows(app.mode, H);
    assert_eq!(app.panels[0].scroll, app.panels[0].entries.len() - rows);
    for _ in 0..200 {
        send(&mut app, up, LEFT, 8, KeyModifiers::NONE);
    }
    assert_eq!((app.panels[0].scroll, app.panels[0].cursor), (0, rows - 1));
}

/// Wherever another window has the keys, the panels below it are not touched.
#[test]
fn what_lies_under_another_window_is_not_pressed() {
    use KeyCode::{Char, F};
    let opens: [&[KeyCode]; 15] = [
        &[Char('\\')],
        &[F(1)],
        &[F(3)],
        &[F(5)],
        &[F(7)],
        &[F(8)],
        &[F(9)],
        &[F(10)],
        &[Char(':')],
        &[Char('\\'), Char('x')],
        &[Char('\\'), Char('p')],
        &[Char('\\'), Char('i')],
        // (not keys: these are opened below)
        &[Char('실')],
        &[Char('속')],
        &[Char('질')],
    ];
    for keys in opens {
        let (_t, mut app) = two_folders();
        app.panels[0].cursor = 3;
        for key in keys {
            match key {
                Char('실') => app.tell_failure(Failure::new("안 됨", "까닭", Vec::new())),
                Char('속') => press_mods(&mut app, Char('i'), KeyModifiers::ALT),
                Char('질') => ask(&mut app, "하나"),
                key => press(&mut app, *key),
            }
            draw_app(&mut app, W, H);
        }
        for col in [LEFT, RIGHT] {
            for row in 0..H {
                for button in [MouseButton::Left, MouseButton::Right] {
                    let kind = MouseEventKind::Down(button);
                    send(&mut app, kind, col, row, KeyModifiers::NONE);
                }
                let down = MouseEventKind::ScrollDown;
                send(&mut app, down, col, row, KeyModifiers::NONE);
            }
        }
        let now = (app.active, app.panels[0].cursor, app.panels[1].cursor);
        assert_eq!(now, (0, 3, 0), "{keys:?}");
        assert!(app.running, "{keys:?}");
        assert!(app.panels.iter().all(|p| p.selected.is_empty()), "{keys:?}");
    }
}

#[test]
fn a_press_takes_the_title_away_and_does_no_more() {
    let (_t, mut app) = two_folders();
    app.show_splash(Duration::from_secs(60));
    draw_app(&mut app, W, H);
    let row = row_of(&app, 0, "f.txt");
    send(
        &mut app,
        MouseEventKind::ScrollDown,
        LEFT,
        row,
        KeyModifiers::NONE,
    );
    assert!(app.splash.is_some());
    assert!(click(&mut app, LEFT, row));
    assert!(app.splash.is_none());
    assert_eq!(name_at_cursor(&app, 0), "..");
}

#[test]
fn a_narrow_screen_has_only_the_panel_it_shows() {
    let (_t, mut app) = two_folders();
    let row = row_of(&app, 0, "f.txt");
    draw_app(&mut app, 70, H);
    let left = MouseEventKind::Down(MouseButton::Left);
    app.handle_event(Event::Mouse(MouseEvent {
        kind: left,
        column: RIGHT,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!((app.active, name_at_cursor(&app, 0)), (0, "f.txt"));
}

/// Where `text` is on the screen, its first cell.
fn find(app: &mut App, text: &str) -> (u16, u16) {
    let rows = draw_app(app, W, H);
    for (y, row) in rows.iter().enumerate() {
        if let Some(at) = row.find(text) {
            use unicode_width::UnicodeWidthStr;
            return (row[..at].width() as u16, y as u16);
        }
    }
    panic!("no {text}:\n{}", rows.join("\n"));
}

/// Presses `text` after it was there for a while.
fn click_on(app: &mut App, text: &str) {
    let (col, row) = find(app, text);
    advance(500);
    click(app, col + 1, row);
}

#[test]
fn a_slot_of_the_key_bar_is_its_key() {
    let (_t, mut app) = two_folders();
    click_on(&mut app, "7새");
    assert!(app.dialog.is_some(), "{:?}", app.status);
    press(&mut app, KeyCode::Esc);
    click_on(&mut app, "F1=");
    assert!(app.screen.is_some());
    press(&mut app, KeyCode::Esc);
    // between two of them there is nothing
    let (col, row) = find(&mut app, "3보");
    assert!(!click(&mut app, col - 1, row));
    // with the mouse's own modifiers, as on the keyboard
    app.set_mode(Mode::Dev);
    let (col, _) = find(&mut app, "7새");
    let left = MouseEventKind::Down(MouseButton::Left);
    send(&mut app, left, col, H - 1, KeyModifiers::NONE);
    assert!(app.dialog.is_some());
}

#[test]
fn an_entry_of_the_leader_menu_is_its_letter() {
    let (_t, mut app) = two_folders();
    press(&mut app, KeyCode::Char('\\'));
    let (col, row) = find(&mut app, "도구");
    // it has just come: the second of two presses is not for it
    assert!(!click(&mut app, col, row));
    advance(499);
    assert!(!click(&mut app, col, row));
    advance(1);
    assert!(click(&mut app, col, row));
    click_on(&mut app, "실패 기록");
    assert!(app.leader.is_none());
    assert!(app.tool_window().is_some(), "{:?}", app.status);
}

#[test]
fn an_entry_of_a_menu_runs() {
    let (_t, mut app) = two_folders();
    press(&mut app, KeyCode::F(9));
    let (col, row) = find(&mut app, "키 설정 보기");
    assert!(!click(&mut app, col, row), "it has just come");
    assert!(app.menu.is_some());
    click_on(&mut app, "키 설정 보기");
    assert!(app.menu.is_none() && app.screen.is_some());
}

#[test]
fn a_button_is_chosen_and_taken_at_once() {
    for (button, gone) in [("[ 취소 ]", false), ("[ 삭제 ]", true)] {
        let (t, mut app) = two_folders();
        app.active = 0;
        app.panels[0].cursor = 3;
        press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
        let (col, row) = find(&mut app, button);
        assert!(!click(&mut app, col + 2, row), "it has just come");
        assert!(app.dialog.is_some());
        advance(500);
        // (what is to be deleted is looked at first)
        super::shell_tests::until(&mut app, App::perm_ready);
        // beside the buttons nothing happens
        assert!(!click(&mut app, col, row + 1));
        click(&mut app, col + 2, row);
        let now = draw_app(&mut app, W, H).join("\n");
        assert!(app.dialog.is_none(), "{button}\n{now}");
        super::shell_tests::until(&mut app, |a| !a.jobs_run());
        assert_eq!(!t.path().join("f.txt").exists(), gone, "{button}");
    }
}

/// Another question in the same place is a new one.
#[test]
fn a_question_after_a_question_waits_as_well() {
    let (_t, mut app) = two_folders();
    let ask = |app: &mut App, text: &str| {
        let buttons = vec!["예".to_string(), "아니오".to_string()];
        let dialog = Dialog::choice("같음", vec![text.to_string()], buttons);
        app.dialog = Some((dialog, PendingAction::Notice));
        find(app, "[ 예 ]")
    };
    let (col, row) = ask(&mut app, "하나");
    advance(1000);
    assert_eq!(ask(&mut app, "둘째"), (col, row));
    assert!(!click(&mut app, col, row));
    assert!(app.dialog.is_some());
    advance(500);
    click(&mut app, col, row);
    assert!(app.dialog.is_none());
}

#[test]
fn a_yes_or_no_question_is_answered_on_its_last_line() {
    let (_t, mut app) = two_folders();
    app.dialog = Some((
        Dialog::confirm("t", vec!["m".into()]),
        PendingAction::Notice,
    ));
    click_on(&mut app, "N/Esc: No");
    assert!(app.dialog.is_none());
}

#[test]
fn the_failure_box_is_closed_on_its_last_line() {
    let (_t, mut app) = two_folders();
    app.tell_failure(Failure::new("안 됨", "까닭", Vec::new()));
    let (col, row) = find(&mut app, "Enter/Esc: 닫기");
    assert!(!click(&mut app, col, row), "it has just come");
    advance(500);
    // its text is no button
    let (text, line) = find(&mut app, "까닭");
    assert!(!click(&mut app, text, line));
    assert!(!app.fail_box.is_empty());
    assert!(!click(&mut app, col - 1, row));
    click(&mut app, col, row);
    assert!(app.fail_box.is_empty());
}

/// The bar is the files': with a window over them it is not pressed.
#[test]
fn the_key_bar_is_not_pressed_under_a_question() {
    let (_t, mut app) = two_folders();
    app.settings.confirm_quit = true;
    let (col, row) = find(&mut app, "F10=");
    click(&mut app, col, row);
    assert!(app.dialog.is_some() && app.running);
    advance(1000);
    // a double click would be F10 twice, which is a yes
    click(&mut app, col, row);
    assert!(app.dialog.is_some() && app.running);
}

/// `click` on the picture that is there: nothing is drawn before it.
fn click_unseen(app: &mut App, (col, row): (u16, u16)) -> bool {
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

fn ask(app: &mut App, text: &str) {
    let buttons = vec!["예".to_string(), "아니오".to_string()];
    let dialog = Dialog::choice("같음", vec![text.to_string()], buttons);
    app.dialog = Some((dialog, PendingAction::Notice));
}

/// The question on the screen is gone and another one is there, not drawn yet.
#[test]
fn a_press_answers_only_the_question_that_is_drawn() {
    let (_t, mut app) = two_folders();
    ask(&mut app, "하나");
    let at = find(&mut app, "[ 예 ]");
    advance(1000);
    ask(&mut app, "둘째");
    assert!(!click_unseen(&mut app, at));
    assert!(app.dialog.is_some());
    // with none open the press is not an Enter for the files
    app.dialog = Some((
        Dialog::confirm("t", vec!["m".into()]),
        PendingAction::Notice,
    ));
    let at = find(&mut app, "Enter: Yes");
    advance(1000);
    app.dialog = None;
    app.panels[0].cursor = 1;
    let cwd = app.panels[0].cwd.clone();
    assert!(!click_unseen(&mut app, at));
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, cwd);
    // nor a letter of a menu that has closed
    press(&mut app, KeyCode::Char('\\'));
    let at = find(&mut app, "도구");
    advance(1000);
    app.leader = None;
    assert!(!click_unseen(&mut app, at));
}

/// The same question again is a new one, whether it was answered with a key
/// or with the mouse.
#[test]
fn a_question_that_comes_again_waits_as_well() {
    let (_t, mut app) = two_folders();
    for by_key in [true, false] {
        ask(&mut app, "하나");
        let at = find(&mut app, "[ 예 ]");
        advance(1000);
        if by_key {
            app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)));
        } else {
            click_unseen(&mut app, at);
        }
        assert!(app.dialog.is_none());
        ask(&mut app, "하나");
        assert!(!click_unseen(&mut app, at), "not drawn yet");
        assert!(!click(&mut app, at.0, at.1), "it has just come");
        assert!(app.dialog.is_some());
        advance(500);
        click(&mut app, at.0, at.1);
        assert!(app.dialog.is_none());
    }
}

/// A button that could not be taken yet does not stay chosen: the next Enter
/// would take it.
#[test]
fn a_button_that_is_refused_is_not_left_chosen() {
    let (t, mut app) = two_folders();
    app.panels[0].cursor = 3;
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    assert!(
        !app.perm_ready(),
        "what is to be deleted is looked at first"
    );
    click_on(&mut app, "[ 삭제 ]");
    let Some((Dialog::Choice { selected, .. }, _)) = &app.dialog else {
        panic!("{:?}", app.status);
    };
    assert_eq!(*selected, 1);
    assert!(t.path().join("f.txt").exists());
}

/// A line of the text that reads like a button is none.
#[test]
fn a_text_like_a_button_is_not_one() {
    let (_t, mut app) = two_folders();
    ask(&mut app, "[ 예 ]");
    let (col, row) = find(&mut app, "[ 예 ]");
    advance(1000);
    assert!(!click(&mut app, col + 1, row));
    assert!(app.dialog.is_some());
}

/// The key bar shows what goes with a modifier that was tapped: that is what
/// its slots do.
#[test]
fn a_slot_does_what_is_written_on_it_after_a_tapped_modifier() {
    let (_t, mut app) = two_folders();
    app.hints.show_sticky(crate::key_hints::Mod::Alt);
    let (col, row) = find(&mut app, "7");
    assert_eq!(row, 0);
    click(&mut app, col, row);
    let (_t, mut other) = two_folders();
    press_mods(&mut other, KeyCode::F(7), KeyModifiers::ALT);
    assert!(app.dialog.is_some());
    assert_eq!(dialog_title(&app), dialog_title(&other));
}

/// What stands in the other panel's place covers that panel.
#[test]
fn the_panel_under_a_log_the_monitor_or_the_shell_is_not_pressed() {
    let shell = |app: &mut App| {
        super::shell_tests::fake_shell(app);
        super::shell_tests::open(app);
        app.leave_shell();
        assert!(app.shell_shown());
    };
    let log = |app: &mut App| {
        app.panels[0].cursor = 3;
        press_mods(app, KeyCode::F(3), KeyModifiers::SHIFT);
        app.follow.as_mut().expect("a log").focused = false;
    };
    let monitor = |app: &mut App| {
        app.monitor = Some(super::monitor_pane::idle());
        app.leave_monitor();
        assert!(app.monitor_beside());
    };
    let opens: [&dyn Fn(&mut App); 3] = [&shell, &log, &monitor];
    for (n, open) in opens.iter().enumerate() {
        for mode in [Mode::Classic, Mode::Dev] {
            let (_t, mut app) = two_folders();
            app.set_mode(mode);
            open(&mut app);
            app.panels[0].cursor = 3;
            let rows = draw_app(&mut app, W, H);
            // (the first and the last row are the key bar)
            for row in 1..H - 1 {
                click(&mut app, RIGHT, row);
                let down = MouseEventKind::ScrollDown;
                send(&mut app, down, RIGHT, row, KeyModifiers::NONE);
            }
            let now = (app.active, app.panels[1].cursor, app.dialog.is_some());
            assert_eq!(now, (0, 0, false), "{n} {mode:?}: {}", rows.join("\n"));
            // the files beside it are
            click(&mut app, LEFT, TOP);
            assert!(app.panels[0].cursor < 3, "{n} {mode:?}");
        }
    }
}
