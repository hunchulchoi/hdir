//! HDIR-415: the cursor is on the cell the next letter goes to, in every field:
//! an input method shows there what is being composed.

use super::*;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

/// Draws, and gives what stands left of the cursor in its row, and what is
/// on it; `None` when no cursor is shown.
fn caret(app: &mut App) -> Option<(String, String)> {
    let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
    t.draw(|f| {
        app.draw(f);
        for cell in &f.buffer_mut().content {
            assert!(!cell.symbol().contains(ui::CARET), "a mark is left");
            assert!(!cell.modifier.contains(Modifier::RAPID_BLINK), "it blinks");
        }
    })
    .unwrap();
    if !t.backend().cursor_visible() {
        return None;
    }
    let at = t.get_cursor_position().unwrap();
    let buf = t.backend().buffer();
    let (mut left, mut x) = (String::new(), 0);
    while x < at.x {
        let sym = buf[(x, at.y)].symbol();
        left.push_str(sym);
        x += sym.width().max(1) as u16;
    }
    Some((left, buf[at].symbol().to_string()))
}

fn hit(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// Types `한글`: the cursor is behind it, and on it after Left (`moves`).
#[track_caller]
fn follows(app: &mut App, what: &str, on: &str, moves: bool) {
    hit(app, "한글");
    let (left, under) = caret(app).unwrap_or_else(|| panic!("{what}: no cursor"));
    assert!(left.ends_with("한글"), "{what}: {left:?}");
    assert_eq!(under, on, "{what}");
    if moves {
        press(app, KeyCode::Left);
        let (left, under) = caret(app).unwrap_or_else(|| panic!("{what}: no cursor"));
        assert!(left.ends_with('한'), "{what}: {left:?}");
        assert_eq!(under, "글", "{what}");
    }
}

#[test]
fn a_box_that_asks_for_a_name_has_the_cursor_and_a_question_has_none() {
    let (_t, mut app) = fixture();
    assert_eq!(caret(&mut app), None, "the files");
    app.panel_action(Action::Mkdir);
    assert!(app.dialog.is_some());
    follows(&mut app, "mkdir", " ", true);
    press(&mut app, KeyCode::Esc);
    assert_eq!(caret(&mut app), None, "closed");
    app.panel_action(Action::Quit);
    assert!(app.dialog.is_some());
    assert_eq!(caret(&mut app), None, "a question");
}

#[test]
fn the_filters_of_the_windows_have_the_cursor_behind_what_is_typed() {
    let (_fake, _t, mut app) = super::docker_pane::env();
    assert_eq!(caret(&mut app), None, "the list");
    hit(&mut app, "/");
    follows(&mut app, "docker", "_", false);
    // longer than the row: the end of it is what counts
    hit(&mut app, &"긴 이름 ".repeat(40));
    follows(&mut app, "docker", "_", false);
    // and what is given back with Backspace is the last letter
    press(&mut app, KeyCode::Backspace);
    assert!(caret(&mut app).unwrap().0.ends_with('한'));
    // a question over the field takes the cursor away
    app.panel_action(Action::Quit);
    assert!(app.dialog.is_some());
    assert_eq!(caret(&mut app), None, "a question over it");
}

/// The mark is a character a file name may have.
#[test]
fn a_name_with_the_mark_in_it_does_not_take_the_cursor() {
    let (t, mut app) = fixture();
    let name = format!("a{}b", ui::CARET);
    if fs::write(t.path().join(&name), "x").is_err() {
        return; // not every file system takes it
    }
    app.panels[0].reload();
    assert!(app.panels[0].entries.iter().any(|e| e.name == *name));
    assert_eq!(caret(&mut app), None, "the files");
    app.panel_action(Action::Mkdir);
    follows(&mut app, "mkdir", " ", true);
}

#[test]
fn the_search_of_the_help_has_the_cursor() {
    let (_t, mut app) = fixture();
    app.panel_action(Action::Help);
    assert!(app.screen.is_some());
    // nothing is typed yet: on the words that ask for it
    let (_, on) = caret(&mut app).expect("the cursor waits");
    assert_eq!(on, crate::i18n::t("글", "t"));
    follows(&mut app, "help", "▏", false);
}

#[test]
fn the_search_of_the_tree_has_the_cursor() {
    let (_t, mut app, _root, _g) = search_tree("");
    assert_eq!(caret(&mut app), None, "the tree");
    hit(&mut app, "/");
    follows(&mut app, "tree", " ", true);
}

#[test]
fn the_list_of_drives_has_the_cursor_behind_its_filter() {
    let mut h = super::server_list::home("Host web\n");
    super::server_list::on(&mut h.app, "로컬");
    follows(&mut h.app, "locations", "_", false);
}

#[test]
fn the_forms_have_the_cursor_in_the_field_typed_into() {
    let mut h = super::server_list::home("Host web\n");
    super::server_list::on(&mut h.app, "로컬");
    super::server_list::choose(&mut h.app, "추가");
    super::server_list::form(&mut h.app);
    follows(&mut h.app, "server", " ", true);

    let (_f, _t, _b, mut app) = super::cron_pane::open("1 * * * * a\n");
    hit(&mut app, "a");
    assert!(app.cron_form.is_some());
    follows(&mut app, "cron", " ", true);

    let Some((_tmp, mut app)) = super::git_pane_writes::to_commit() else {
        return;
    };
    super::git_pane_writes::form(&mut app);
    follows(&mut app, "commit title", " ", true);
    press(&mut app, KeyCode::Tab);
    follows(&mut app, "commit body", " ", true);
}

#[test]
fn the_followed_log_has_the_cursor_in_its_filter() {
    let (t, mut app) = fixture();
    let (_tx, rx) = std::sync::mpsc::channel();
    let path = t.path().join("a.log");
    app.follow = Some(FollowPane::with_follower(
        path,
        crate::follow_src::Follower::detached(rx),
    ));
    app.follow.as_mut().unwrap().focused = true;
    assert_eq!(caret(&mut app), None, "the log");
    hit(&mut app, "&");
    follows(&mut app, "log", "_", false);
}
