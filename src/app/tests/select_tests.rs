//! HDIR-423: text on the screen is chosen by dragging, and copied. No test
//! here reaches a clipboard: the text goes out as for a terminal (`osc_out`).

use super::job_window::{advance, fake_mono};
use super::shell_tests::{fake_shell, open, until};
use super::*;
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use ratatui::style::Modifier;

const W: u16 = 100;
const H: u16 = 20;
const LEFT: MouseButton = MouseButton::Left;

/// The fixture folder on both sides, with a clipboard that is no real one.
fn files() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.mono = fake_mono;
    app.clip_env.ssh = true;
    draw_app(&mut app, W, H);
    (t, app)
}

fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) -> bool {
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

/// Pressed at `from`, moved to `to` and let go; drawn after each.
fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(LEFT), from);
    draw_app(app, W, H);
    mouse(app, MouseEventKind::Drag(LEFT), to);
    draw_app(app, W, H);
    mouse(app, MouseEventKind::Up(LEFT), to);
    draw_app(app, W, H);
}

/// What the copy key puts into the clipboard.
fn copied(app: &mut App) -> Option<String> {
    app.osc_out.clear();
    if !app.copy_chosen() {
        assert!(app.osc_out.is_empty());
        return None;
    }
    let out = app.osc_out.back().expect("it is copied").clone();
    let is = |text: &str| {
        let wrap = crate::clipboard::Wrap::Plain;
        crate::clipboard::emit(text.as_bytes(), wrap).unwrap() == out
    };
    let text = app.chosen_text().unwrap().to_string();
    assert!(is(&text));
    Some(text)
}

/// Where `text` begins on the screen.
fn find(app: &mut App, text: &str) -> (u16, u16) {
    use unicode_width::UnicodeWidthStr;
    let rows = draw_app(app, W, H);
    let at = |(y, r): (usize, &String)| Some((r[..r.find(text)?].width() as u16, y as u16));
    let found = rows.iter().enumerate().find_map(at);
    found.unwrap_or_else(|| panic!("{text}\n{}", rows.join("\n")))
}

/// The cells that are shown the other way round.
fn marked(app: &mut App) -> usize {
    let mut t = Terminal::new(TestBackend::new(W, H)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let cells = t.backend().buffer().content().iter();
    let on = cells.filter(|c| c.modifier.contains(Modifier::REVERSED));
    on.count()
}

#[test]
fn text_of_the_shell_is_chosen_within_the_shell() {
    let (_t, mut app) = files();
    let (seen, _) = fake_shell(&mut app);
    open(&mut app);
    draw_app(&mut app, W, H);
    let (_, cols) = seen.size();
    let long: String = "0123456789".chars().cycle().take(cols.into()).collect();
    seen.says(&format!("first one\r\n{long}more\r\nlast\r\n"));
    app.tick();
    let from = find(&mut app, "one");
    let to = find(&mut app, "last");
    drag(&mut app, from, (to.0 + 1, to.1));
    // (a line that was too long for the pane is one line)
    let want = format!("one\n{long}more\nla");
    assert_eq!(copied(&mut app), Some(want));
    // (the first line from its seventh letter, two rows and two letters)
    assert_eq!(marked(&mut app), usize::from(cols) * 3 - 6 + 2);
    assert_eq!(seen.take_sent(), "", "the program gets nothing of it");
    // up and out of the pane: no farther than it reaches
    drag(&mut app, (from.0 + 2, from.1), (0, 0));
    assert_eq!(copied(&mut app).as_deref(), Some("first one"));
    // what is typed ends it, and new output there as well
    press_event(&mut app, KeyCode::Char('x'));
    assert_eq!(copied(&mut app), None);
    drag(&mut app, from, (from.0 + 2, from.1));
    assert_eq!(copied(&mut app).as_deref(), Some("one"));
    seen.says("\x1b[H\x1b[2Jother");
    app.tick();
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app), None);
    assert_eq!(marked(&mut app), 0);
}

#[test]
fn text_of_the_viewer_and_of_a_failure_is_chosen() {
    let (t, mut app) = files();
    fs::write(t.path().join("f.txt"), "alpha\nbeta\ngamma\n").unwrap();
    app.panels[0].cursor = 3;
    press(&mut app, KeyCode::F(3));
    until(&mut app, |a| a.viewer.is_some());
    while !draw_app(&mut app, W, H).iter().any(|r| r.contains("alpha")) {
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    let (x, y) = find(&mut app, "alpha");
    drag(&mut app, (x + 2, y), (x + 1, y + 1));
    assert_eq!(copied(&mut app).as_deref(), Some("pha\nbe"));
    // a key ends it
    press_event(&mut app, KeyCode::Down);
    assert_eq!(copied(&mut app), None);
    press(&mut app, KeyCode::Esc);
    app.tell_failure(crate::fail_box::Failure::new(
        "안 됨",
        "한글 까닭",
        Vec::new(),
    ));
    let (x, y) = find(&mut app, "한글");
    drag(&mut app, (x + 1, y), (x + 5, y));
    assert_eq!(copied(&mut app).as_deref(), Some("한글 까"));
}

fn press_event(app: &mut App, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::from(code)));
    draw_app(app, W, H);
}

#[test]
fn dragging_in_a_list_chooses_text_and_does_nothing_to_the_files() {
    let (t, mut app) = files();
    let list = |t: &TempDir| {
        let names = fs::read_dir(t.path()).unwrap();
        let mut names: Vec<_> = names.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = list(&t);
    let from = find(&mut app, "adir");
    // to the other panel: the text is of the first one only
    drag(&mut app, from, (90, from.1 + 1));
    let text = copied(&mut app).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.starts_with("adir") && text.contains("bdir"), "{text}");
    assert_eq!(text.matches("adir").count(), 1, "{text}");
    assert_eq!((app.active, app.panels[0].cursor), (0, 1));
    assert!(app.panels[0].selected.is_empty() && app.dialog.is_none());
    assert_eq!(list(&t), before);
    // the next press takes it away, and is one press
    draw_app(&mut app, W, H);
    assert!(mouse(&mut app, MouseEventKind::Down(LEFT), (5, 18)));
    assert_eq!(copied(&mut app), None);
    assert_eq!(marked(&mut app), 0);
}

/// Where a press does something at once, nothing is chosen by moving on.
#[test]
fn no_text_is_chosen_from_what_is_pressed() {
    let (_t, mut app) = files();
    let (x, _) = find(&mut app, "메뉴");
    drag(&mut app, (x, 0), (x + 20, 5));
    assert!(app.menu.is_some());
    assert_eq!(copied(&mut app), None);
    super::job_window::advance(1000);
    draw_app(&mut app, W, H);
    // outside a window there is nothing either
    drag(&mut app, (1, 17), (30, 17));
    assert_eq!(copied(&mut app), None);
    // a button that cannot be pressed yet is none all the same
    let (_t, mut app) = files();
    app.tell_failure(crate::fail_box::Failure::new("안 됨", "까닭", Vec::new()));
    let (x, y) = find(&mut app, "닫기");
    drag(&mut app, (x, y), (x + 3, y));
    assert!(app.fail_box_visible());
    assert_eq!(copied(&mut app), None);
    // moved without a press, and with another button
    let (_t, mut app) = files();
    mouse(&mut app, MouseEventKind::Drag(LEFT), (9, 9));
    assert_eq!(copied(&mut app), None);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Right), (5, 5));
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Right), (9, 9));
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app), None);
}

/// The pointer may be faster than the pictures: what counts is what is there
/// when the text is shown.
#[test]
fn a_drag_between_two_pictures_is_of_what_is_drawn_next() {
    // nothing changed: it is as ever
    let (_t, mut app) = files();
    let at = find(&mut app, "adir");
    mouse(&mut app, MouseEventKind::Down(LEFT), at);
    assert!(mouse(
        &mut app,
        MouseEventKind::Drag(LEFT),
        (at.0 + 3, at.1)
    ));
    mouse(&mut app, MouseEventKind::Up(LEFT), (at.0 + 3, at.1));
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app).as_deref(), Some("adir"));
    // the press closed what it was on
    let (_t, mut app) = files();
    app.palette_paste_gap = Duration::ZERO;
    press(&mut app, KeyCode::Char('ㅁ'));
    let (x, y) = find(&mut app, "ㅁ");
    mouse(&mut app, MouseEventKind::Down(LEFT), (x, y));
    assert!(app.hangul_notice.is_none());
    mouse(&mut app, MouseEventKind::Drag(LEFT), (x + 9, y + 1));
    draw_app(&mut app, W, H);
    mouse(&mut app, MouseEventKind::Drag(LEFT), (x + 12, y + 1));
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app), None);
    // a window came up over the list while it was dragged in
    let (_t, mut app) = files();
    let at = find(&mut app, "adir");
    drag(&mut app, at, (at.0 + 3, at.1));
    assert!(copied(&mut app).is_some());
    mouse(&mut app, MouseEventKind::Down(LEFT), at);
    draw_app(&mut app, W, H);
    mouse(&mut app, MouseEventKind::Drag(LEFT), (at.0 + 3, at.1));
    draw_app(&mut app, W, H);
    app.tell_failure(crate::fail_box::Failure::new("안 됨", "까닭", Vec::new()));
    mouse(&mut app, MouseEventKind::Drag(LEFT), (at.0 + 40, at.1 + 9));
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app), None);
    mouse(&mut app, MouseEventKind::Drag(LEFT), (at.0 + 41, at.1 + 9));
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app), None, "nor by moving on");
}

/// A press that opened something else: moving on is not in that.
#[test]
fn what_a_press_opened_is_not_chosen_from() {
    let (t, mut app) = files();
    fs::write(t.path().join("f.txt"), "alpha\nbeta\n").unwrap();
    let at = find(&mut app, "adir");
    mouse(&mut app, MouseEventKind::Down(LEFT), at);
    draw_app(&mut app, W, H);
    app.tell_failure(crate::fail_box::Failure::new("안 됨", "까닭", Vec::new()));
    draw_app(&mut app, W, H);
    mouse(&mut app, MouseEventKind::Drag(LEFT), (at.0 + 30, at.1 + 4));
    draw_app(&mut app, W, H);
    assert_eq!(copied(&mut app), None);
}

// ---- in a terminal (HDIR-503) ----

/// What went out to the terminal's clipboard.
fn sent(app: &mut App) -> Vec<String> {
    let bytes = std::mem::take(&mut app.osc_out);
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    bytes.into_iter().map(text).collect()
}

fn osc(text: &str) -> String {
    let wrap = crate::clipboard::Wrap::Plain;
    let out = crate::clipboard::emit(text.as_bytes(), wrap).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn what_was_chosen_in_a_terminal_is_copied_as_the_button_is_let_go() {
    let (_t, mut app) = files();
    let from = find(&mut app, "adir");
    let to = (from.0 + 3, from.1);
    mouse(&mut app, MouseEventKind::Down(LEFT), from);
    mouse(&mut app, MouseEventKind::Drag(LEFT), to);
    app.tick();
    // the button is still down
    draw_app(&mut app, W, H);
    app.tick();
    assert!(sent(&mut app).is_empty() && !app.copy_is_due());
    // (in one go with the last step of the drag: nothing was drawn yet)
    mouse(&mut app, MouseEventKind::Drag(LEFT), (to.0 - 1, to.1));
    mouse(&mut app, MouseEventKind::Up(LEFT), (to.0 - 1, to.1));
    app.tick();
    assert!(sent(&mut app).is_empty());
    // the loop does not wait to draw it and to look again
    assert!(app.copy_is_due() && app.next_look() < Duration::from_millis(50));
    draw_app(&mut app, W, H);
    assert!(app.tick(), "the status line says so");
    assert_eq!(sent(&mut app), [osc("adi")]);
    assert!(app.status.as_deref().unwrap().contains('1'));
    // once
    draw_app(&mut app, W, H);
    app.tick();
    assert!(sent(&mut app).is_empty() && !app.copy_is_due());
    // it stays to be seen until something is pressed
    assert_eq!(app.chosen_text(), Some("adi"));
}

#[test]
fn nothing_chosen_leaves_the_clipboard() {
    let (_t, mut app) = files();
    let from = find(&mut app, "adir");
    // a click
    mouse(&mut app, MouseEventKind::Down(LEFT), from);
    mouse(&mut app, MouseEventKind::Up(LEFT), from);
    draw_app(&mut app, W, H);
    app.tick();
    assert!(sent(&mut app).is_empty() && !app.copy_is_due());
    // empty rows of the list
    drag(&mut app, (from.0, H - 6), (from.0 + 9, H - 5));
    app.tick();
    assert!(app.chosen_text().is_none_or(|t| t.trim().is_empty()));
    assert!(sent(&mut app).is_empty() && !app.copy_is_due());
    // a key before it could be copied
    mouse(&mut app, MouseEventKind::Down(LEFT), from);
    mouse(&mut app, MouseEventKind::Drag(LEFT), (from.0 + 3, from.1));
    draw_app(&mut app, W, H);
    mouse(&mut app, MouseEventKind::Up(LEFT), (from.0 + 3, from.1));
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)));
    app.tick();
    assert!(sent(&mut app).is_empty() && !app.copy_is_due());
}

/// A list that is read again under the pointer: what was shown as chosen is
/// copied, not what stands there now.
#[test]
fn what_was_seen_is_copied_though_the_list_has_changed_since() {
    let (_t, mut app) = files();
    let from = find(&mut app, "adir");
    let to = (from.0 + 3, from.1);
    let choose = |app: &mut App| {
        // (not the second of two presses)
        advance(1_000);
        mouse(app, MouseEventKind::Down(LEFT), from);
        mouse(app, MouseEventKind::Drag(LEFT), to);
        draw_app(app, W, H);
        assert_eq!(app.chosen_text(), Some("adir"));
    };
    let rename = |app: &mut App, name: &str| {
        let e = app.panels[0].entries.iter_mut();
        for e in e.filter(|e| e.name == "adir" || e.name == "zdir") {
            e.name = name.into();
        }
        draw_app(app, W, H);
    };
    choose(&mut app);
    rename(&mut app, "zdir");
    assert_eq!(app.chosen_text(), None);
    app.tick();
    assert!(sent(&mut app).is_empty(), "the button is down");
    mouse(&mut app, MouseEventKind::Up(LEFT), to);
    draw_app(&mut app, W, H);
    app.tick();
    assert_eq!(sent(&mut app), [osc("adir")]);
    // moving on chooses among what is there now
    rename(&mut app, "adir");
    choose(&mut app);
    rename(&mut app, "zdir");
    mouse(&mut app, MouseEventKind::Drag(LEFT), (to.0 - 1, to.1));
    mouse(&mut app, MouseEventKind::Up(LEFT), (to.0 - 1, to.1));
    draw_app(&mut app, W, H);
    app.tick();
    assert_eq!(sent(&mut app), [osc("zdi")]);
    // a key, or a window over the list: it is not wanted any more
    for over in [false, true] {
        rename(&mut app, "adir");
        choose(&mut app);
        rename(&mut app, "zdir");
        if over {
            app.tell_failure(crate::fail_box::Failure::new("안 됨", "까닭", Vec::new()));
            draw_app(&mut app, W, H);
        } else {
            app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)));
        }
        mouse(&mut app, MouseEventKind::Up(LEFT), to);
        draw_app(&mut app, W, H);
        app.tick();
        assert!(sent(&mut app).is_empty(), "{over}");
    }
}

/// The window has a copy key: a drag alone changes no clipboard there.
#[test]
fn in_the_window_nothing_is_copied_without_its_key() {
    let (_t, mut app) = files();
    app.show_in_window();
    let from = find(&mut app, "adir");
    drag(&mut app, from, (from.0 + 3, from.1));
    app.tick();
    assert!(sent(&mut app).is_empty() && !app.copy_is_due());
    assert_eq!(app.chosen_text(), Some("adir"));
}

#[test]
fn the_leader_menu_turns_the_mouse_off_and_on_for_this_run() {
    let (_t, mut app) = files();
    let hit = |app: &mut App| {
        for c in ['\\', 'z', 's'] {
            press_event(app, KeyCode::Char(c));
        }
        draw_app(app, W, H);
    };
    assert!(app.wants_mouse());
    let from = find(&mut app, "adir");
    drag(&mut app, from, (from.0 + 3, from.1));
    hit(&mut app);
    assert!(!app.wants_mouse());
    assert!(app.status.as_deref().unwrap().contains("mouse = false"));
    assert_eq!(app.chosen_text(), None);
    hit(&mut app);
    assert!(app.wants_mouse());
    assert!(app.status.as_deref().unwrap().contains("키를 누른 채 끌기"));
    // the window has its own
    app.show_in_window();
    app.status = None;
    hit(&mut app);
    assert!(app.wants_mouse());
    assert!(app.status.is_some(), "why not");
}

#[test]
fn the_setting_decides_until_the_menu_does() {
    let (_t, mut app) = fixture();
    let config = config_with("mouse = false\n");
    app.configure(Some(config.path().to_path_buf()), None);
    assert!(!app.wants_mouse());
    app.toggle_mouse();
    assert!(app.wants_mouse());
    assert!(!app.status.as_deref().unwrap().contains("mouse = false"));
    // a reload that says the same leaves it, another setting wins
    app.reload_config();
    settle_task(&mut app);
    assert!(app.wants_mouse());
    app.toggle_mouse();
    assert!(!app.wants_mouse());
    fs::write(config.path().join("config.toml"), "mouse = true\n").unwrap();
    app.reload_config();
    settle_task(&mut app);
    assert!(app.wants_mouse());
}
