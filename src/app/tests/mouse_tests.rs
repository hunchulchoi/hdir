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
    let opens: [&[KeyCode]; 12] = [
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
    ];
    for keys in opens {
        let (_t, mut app) = two_folders();
        app.panels[0].cursor = 3;
        for key in keys {
            press(&mut app, *key);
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
