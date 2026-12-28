//! HDIR-484: the keys of a pasted text answer no question. A terminal on
//! Windows, and every terminal while a question is open, gives them as if
//! they were typed.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::burst::Filter;
use crate::dropin;
use ratatui::crossterm::event::Event;
use std::cell::RefCell;
use std::collections::VecDeque;

const PRESETS: [&str; 2] = ["mdir", "vim"];

/// The cursor is on `f.txt`; the clock stands still.
fn on_a_file(preset: &str) -> (TempDir, App, Fake) {
    let (t, mut app, fake) = fixture_trash();
    app.mono = fake_mono;
    app.settings.keymap = crate::keymap::Keymap::preset(preset).unwrap();
    app.settings.confirm_quit = true;
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].current().unwrap().name, "f.txt");
    (t, app, fake)
}

/// `events` are all there at once, and read as the terminal's loop does it.
fn arrive(app: &mut App, events: Vec<Event>) {
    let filter = RefCell::new(Filter::<Event>::default());
    let source = RefCell::new(VecDeque::from(events));
    let mut poll = || {
        filter.borrow_mut().poll(
            &mut || Ok(!source.borrow().is_empty()),
            &mut || Ok(source.borrow_mut().pop_front().unwrap()),
            &|_| false,
        )
    };
    let at = Instant::now();
    let mut dirty = false;
    while app.running && poll().unwrap() {
        dirty = crate::burst::drain(
            dirty,
            &mut || at,
            &mut poll,
            &mut || {
                filter
                    .borrow_mut()
                    .read(&mut || Ok(source.borrow_mut().pop_front().unwrap()))
            },
            &mut |event, burst| app.handle_burst_event(event, burst, &filter),
        )
        .unwrap();
        app.burst = false;
    }
}

fn typed(app: &mut App, code: KeyCode) {
    arrive(app, vec![Event::Key(KeyEvent::from(code))]);
}

fn trash_asked(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::Trash { .. })))
}

fn trashed(app: &mut App, fake: &Fake) -> usize {
    wait_idle(app);
    fake.trashed.lock().unwrap().len()
}

/// It said that it passed a key over.
fn said(app: &App) -> bool {
    let status = app.status.as_deref();
    status.is_some_and(|s| s.contains("한꺼번에"))
}

/// Then the user answers it.
fn answered_later(app: &mut App, fake: &Fake) {
    advance(100);
    typed(app, KeyCode::Char('y'));
    assert!(app.dialog.is_none());
    assert_eq!(trashed(app, fake), 1);
}

#[test]
fn a_pasted_name_deletes_nothing_and_does_not_quit() {
    for preset in PRESETS {
        for text in [
            r"\\day\y.txt",
            r"\\data\yes\my.txt",
            r"\\Update\y.txt",
            r"\\nas\diary.txt",
            "day.txt",
            "quay.txt",
            "qq",
            "d\r",
            "q\r",
        ] {
            let (_t, mut app, fake) = on_a_file(preset);
            arrive(&mut app, dropin::keys(text));
            assert!(app.running, "{preset} {text}");
            assert_eq!(trashed(&mut app, &fake), 0, "{preset} {text}");
        }
    }
}

#[test]
fn a_path_dropped_while_the_question_is_open_is_no_answer() {
    for preset in PRESETS {
        for text in [r"C:\data\my.txt", "/data/my.txt", "x\r", "y\r"] {
            let (_t, mut app, fake) = on_a_file(preset);
            typed(&mut app, KeyCode::F(8));
            advance(1000);
            arrive(&mut app, dropin::keys(text));
            assert!(trash_asked(&app), "{preset} {text}");
            assert!(said(&app), "{preset} {text}: {:?}", app.status);
            assert_eq!(trashed(&mut app, &fake), 0);
            answered_later(&mut app, &fake);
        }
    }
}

#[test]
fn esc_and_n_of_a_paste_still_say_no() {
    for text in ["xn", "yn", "x\x1b"] {
        let (_t, mut app, fake) = on_a_file("vim");
        typed(&mut app, KeyCode::F(8));
        arrive(&mut app, dropin::keys(text));
        assert!(app.dialog.is_none(), "{text:?}");
        assert_eq!(trashed(&mut app, &fake), 0);
    }
}

/// One burst is 64 keys at most: the `y` is read alone, after a redraw.
#[test]
fn the_last_key_of_a_long_paste_is_no_answer_either() {
    for len in [65, 200] {
        let text = format!("d{}y", "x".repeat(len - 2));
        let (_t, mut app, fake) = on_a_file("vim");
        arrive(&mut app, dropin::keys(&text));
        assert!(trash_asked(&app), "{len}");
        assert!(said(&app), "{len}: {:?}", app.status);
        assert_eq!(trashed(&mut app, &fake), 0, "{len}");
        answered_later(&mut app, &fake);
    }
}

/// Windows gives a long paste in waves with a little time between them.
#[test]
fn a_key_soon_after_a_paste_is_a_part_of_it() {
    let (_t, mut app, fake) = on_a_file("vim");
    arrive(&mut app, dropin::keys("dxx"));
    assert!(trash_asked(&app));
    // each one starts the time again
    for wait in [49, 99, 99] {
        app.status = None;
        advance(wait);
        typed(&mut app, KeyCode::Char('y'));
        assert!(trash_asked(&app) && said(&app), "{wait}");
    }
    assert_eq!(trashed(&mut app, &fake), 0);
    answered_later(&mut app, &fake);
}

#[test]
fn a_paste_told_as_one_is_no_answer() {
    let paste = |app: &mut App, text: &str| arrive(app, vec![Event::Paste(text.into())]);
    for texts in [vec!["day.txt"], vec!["d", "y"], vec!["d", "\r"]] {
        let (_t, mut app, fake) = on_a_file("vim");
        for text in &texts {
            paste(&mut app, text);
            assert!(trash_asked(&app), "{texts:?}");
            advance(1000);
        }
        assert_eq!(trashed(&mut app, &fake), 0, "{texts:?}");
        answered_later(&mut app, &fake);
    }
    for preset in PRESETS {
        let (_t, mut app, _fake) = on_a_file(preset);
        for text in ["quay.txt", "y", "q", "\r"] {
            paste(&mut app, text);
            advance(1000);
            assert!(app.running && app.dialog.is_some(), "{preset} {text:?}");
        }
    }
}

/// The loop reads a paste of one key by itself, and as no burst.
#[test]
fn a_replayed_key_is_pasted_also_when_it_comes_alone() {
    let (_t, mut app, fake) = on_a_file("vim");
    typed(&mut app, KeyCode::Char('d'));
    advance(1000);
    let filter = RefCell::new(Filter::<Event>::default());
    app.handle_event(Event::Paste("y".into()));
    app.tick_for(&filter);
    let mut never = || -> std::io::Result<Event> { panic!("nothing is there") };
    let key = filter.borrow_mut().read(&mut never).unwrap();
    app.handle_burst_event(key, false, &filter);
    assert!(trash_asked(&app));
    assert_eq!(trashed(&mut app, &fake), 0);
}

/// Over a slow line two keys typed one after the other arrive together.
#[test]
fn a_quick_y_is_passed_over_once_and_counts_when_pressed_again() {
    let (_t, mut app, fake) = on_a_file("vim");
    arrive(&mut app, dropin::keys("dy"));
    assert!(trash_asked(&app) && said(&app));
    answered_later(&mut app, &fake);
    // one after the other they are two decisions, however quick
    let (_t, mut app, fake) = on_a_file("vim");
    typed(&mut app, KeyCode::Char('d'));
    typed(&mut app, KeyCode::Char('y'));
    assert_eq!(trashed(&mut app, &fake), 1);
}

/// "Delete all the same?" is answered by its buttons.
#[test]
fn a_question_with_buttons_is_not_answered_by_a_paste() {
    let (t, mut app, fake) = on_a_file("mdir");
    let action = PendingAction::TrashAfterProblem {
        paths: vec![t.path().join("f.txt")],
        asked: Vec::new(),
    };
    app.dialog = Some((App::ask_again_dialog(vec!["f.txt".into()]), action));
    arrive(&mut app, dropin::keys("\t\r"));
    assert!(app.dialog.is_some() && said(&app));
    assert_eq!(trashed(&mut app, &fake), 0);
    advance(100);
    typed(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(trashed(&mut app, &fake), 1);
}
