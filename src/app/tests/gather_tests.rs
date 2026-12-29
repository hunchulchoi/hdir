//! HDIR-479: a drop onto a terminal that gives a paste as single keys (the
//! console of Windows). The terminal and the disk are made up here, so that
//! it runs everywhere; `tests/windows_drop.rs` has a real console.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::burst::Filter;
use crate::dropin;
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use std::cell::RefCell;
use std::collections::VecDeque;

const PATH: &str = r"C:\Users\홍길동\day one.txt";

/// The console, and the loop that reads it.
struct Console {
    app: App,
    fake: Fake,
    filter: RefCell<Filter<Event>>,
    waiting: RefCell<VecDeque<Event>>,
    dirty: bool,
    /// What the disk was asked about.
    asked: Arc<Mutex<Vec<PathBuf>>>,
    _tmp: TempDir,
}

/// The cursor is on `f.txt`, and only what begins with `C:\Users` is there.
fn console(preset: &str) -> Console {
    let (tmp, mut app, fake) = fixture_trash();
    app.mono = fake_mono;
    app.settings.keymap = crate::keymap::Keymap::preset(preset).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    app.incoming.bare = true;
    app.incoming.kind_of = Arc::new(move |p| {
        log.lock().unwrap().push(p.to_path_buf());
        let there = p.to_string_lossy().starts_with(r"C:\Users");
        there.then_some(SrcKind::File)
    });
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].current().unwrap().name, "f.txt");
    Console {
        app,
        fake,
        filter: Default::default(),
        waiting: Default::default(),
        dirty: false,
        asked,
        _tmp: tmp,
    }
}

impl Console {
    /// Each key with its release, as the console gives a text.
    fn arrives(&self, text: &str) {
        for event in dropin::keys(text) {
            let Event::Key(key) = event else {
                panic!("{event:?}")
            };
            let up = KeyEvent::new_with_kind(key.code, key.modifiers, KeyEventKind::Release);
            self.waiting.borrow_mut().extend([event, Event::Key(up)]);
        }
    }

    /// A key pressed by itself: the console gives it with its release, both
    /// at once (ssh into Windows does this for every key).
    fn presses(&self, code: KeyCode, mods: KeyModifiers) {
        let down = KeyEvent::new(code, mods);
        let up = KeyEvent::new_with_kind(code, mods, KeyEventKind::Release);
        self.waiting
            .borrow_mut()
            .extend([Event::Key(down), Event::Key(up)]);
    }

    /// Once around the loop.
    fn round(&mut self) {
        let (filter, waiting) = (&self.filter, &self.waiting);
        let mut poll = || {
            filter.borrow_mut().poll(
                &mut || Ok(!waiting.borrow().is_empty()),
                &mut || Ok(waiting.borrow_mut().pop_front().unwrap()),
                &crate::key_hints::is_noise,
            )
        };
        let queued = self.dirty && poll().unwrap();
        self.dirty = false;
        let app = &mut self.app;
        let at = Instant::now();
        let waits = poll().unwrap();
        for event in filter.borrow_mut().take_noise() {
            app.handle_event(event);
        }
        if waits {
            self.dirty = crate::burst::drain(
                queued,
                &mut || at,
                &mut poll,
                &mut || {
                    filter
                        .borrow_mut()
                        .read(&mut || Ok(waiting.borrow_mut().pop_front().unwrap()))
                },
                &mut |event, burst| {
                    for noise in filter.borrow_mut().take_noise_before() {
                        app.handle_event(noise);
                    }
                    app.handle_burst_event(event, burst, filter)
                },
            )
            .unwrap();
            app.burst = false;
            // what came after the last event, as `main.rs` does it
            for event in filter.borrow_mut().take_noise() {
                self.dirty |= app.handle_event(event);
            }
        }
        self.dirty |= app.tick_for(filter);
    }

    /// Until all is read, looked for and typed: the clock goes on meanwhile.
    fn settles(&mut self) {
        let start = Instant::now();
        let mut still = 0;
        while still < 3 {
            let before = self.app.drop_is_awaited();
            self.round();
            // (the worker's time is no time of this clock)
            if !self.app.drop_is_checked() {
                advance(60);
            }
            let idle = !before && !self.app.drop_is_awaited() && self.waiting.borrow().is_empty();
            still = if idle && !self.dirty { still + 1 } else { 0 };
            assert!(start.elapsed() < Duration::from_secs(30), "it never ends");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn asks(&self) -> bool {
        matches!(self.app.dialog, Some((_, PendingAction::Dropped { .. })))
    }

    /// No key of the text did anything.
    fn untouched(&self) -> bool {
        self.app.cmdline.is_none() && self.app.leader.is_none() && self.app.status.is_none()
    }

    fn line(&self) -> Option<&str> {
        self.app.cmdline.as_ref().map(|c| c.value.as_str())
    }
}

#[test]
fn a_dropped_path_that_comes_as_keys_asks_what_to_do_with_the_file() {
    for preset in ["mdir", "vim"] {
        let one = PATH.to_string();
        let two = format!(r#""{PATH}" C:\Users\b.txt"#);
        for (text, files) in [
            (one.clone(), 1),
            (format!("\"{one}\""), 1),
            (two, 2),
            (format!("{one}\r"), 1),
        ] {
            let mut c = console(preset);
            c.arrives(&text);
            c.settles();
            assert!(c.asks(), "{preset} {text}: {:?}", c.app.status);
            assert!(c.untouched(), "{preset} {text}");
            let asked = c.asked.lock().unwrap();
            assert_eq!(asked.len(), files, "{asked:?}");
            assert_eq!(asked[0], PathBuf::from(PATH));
        }
    }
}

/// The terminal comes to the front, or the pointer moves, just before.
#[test]
fn another_event_in_front_does_not_hide_a_path() {
    let mut c = console("mdir");
    c.waiting.borrow_mut().push_back(Event::FocusGained);
    c.arrives(PATH);
    c.settles();
    assert!(c.asks(), "{:?}", c.app.status);
}

/// More than one burst, and the pieces apart.
#[test]
fn a_long_drop_that_comes_in_pieces_is_one() {
    let mut c = console("mdir");
    let names: Vec<String> = (0..40).map(|i| format!(r"C:\Users\day {i}.txt")).collect();
    let text: String = names.iter().map(|n| format!("\"{n}\" ")).collect();
    let letters: Vec<char> = text.chars().collect();
    for piece in letters.chunks(300) {
        c.arrives(&piece.iter().collect::<String>());
        while !c.waiting.borrow().is_empty() {
            c.round();
        }
        advance(50);
        c.round();
        assert!(c.untouched());
        assert!(c.app.dialog.is_none(), "not whole yet");
    }
    c.settles();
    assert!(c.asks(), "{:?}", c.app.status);
    assert_eq!(c.asked.lock().unwrap().len(), 40);
}

#[test]
fn a_piece_that_is_a_single_key_belongs_to_it() {
    let mut c = console("vim");
    let (last, most) = (PATH.chars().last().unwrap(), PATH.len() - 1);
    c.arrives(&PATH[..most]);
    c.round();
    advance(50);
    c.arrives(&last.to_string());
    c.settles();
    assert!(c.asks());
    assert_eq!(*c.asked.lock().unwrap(), [PathBuf::from(PATH)]);
}

/// The time is hdir's own, which may have been busy with something else.
#[test]
fn a_slow_hdir_does_not_take_half_a_path() {
    let mut c = console("mdir");
    c.arrives(&PATH[..9]);
    c.round();
    advance(5000);
    // the rest has come, and is not read yet
    c.arrives(&PATH[9..]);
    c.app.tick_for(&c.filter);
    assert!(!c.app.drop_is_checked());
    c.round();
    assert!(!c.app.drop_is_checked());
    c.settles();
    assert!(c.asks());
    assert_eq!(*c.asked.lock().unwrap(), [PathBuf::from(PATH)]);
}

/// The keys come back once, as those of a paste: no answer, no second look.
#[test]
fn a_path_that_is_not_there_is_the_keys_it_was() {
    for preset in ["mdir", "vim"] {
        for text in [
            r"\\day\y.txt",
            r"\\data\yes\my.txt",
            r"\\Update\y.txt",
            r"D:\none\a.txt",
        ] {
            let mut held = console(preset);
            held.arrives(text);
            held.settles();
            assert_eq!(held.asked.lock().unwrap().len(), 1, "{preset} {text}");
            assert!(!held.asks());
            wait_idle(&mut held.app);
            assert!(held.app.running);
            assert!(held.fake.trashed.lock().unwrap().is_empty(), "{text}");
            // as on a terminal that nothing is held back on
            let mut typed = console(preset);
            typed.app.incoming.bare = false;
            typed.arrives(text);
            typed.settles();
            assert_eq!(held.line(), typed.line(), "{preset} {text}");
            let kind =
                |c: &Console| (c.app.dialog.as_ref()).map(|(d, _)| std::mem::discriminant(d));
            assert_eq!(kind(&held), kind(&typed), "{preset} {text}");
        }
    }
}

#[test]
fn a_text_that_is_no_path_is_typed_at_once() {
    let mut c = console("mdir");
    c.arrives("C:cd x");
    c.round();
    assert_eq!(c.line(), Some("cd x"));
    // a path in the middle of it is a part of it
    let mut c = console("mdir");
    c.arrives(&format!(":cd {PATH}"));
    c.round();
    assert_eq!(c.line(), Some(&*format!("cd {PATH}")));
    // and so is a key that is no letter
    let mut c = console("mdir");
    c.arrives("C:\\Users");
    let esc = Event::Key(KeyEvent::from(KeyCode::Esc));
    c.waiting.borrow_mut().push_back(esc);
    c.round();
    assert!(c.app.incoming.gathered.is_none());
    assert_eq!(c.line(), None, "Esc closed it");
}

#[test]
fn keys_of_a_person_wait_for_nothing() {
    let mut c = console("vim");
    c.app.panels[0].cursor = 0;
    // one alone
    c.arrives("j");
    c.round();
    assert_eq!(c.app.panels[0].cursor, 1);
    // held down, two of them waiting
    c.arrives("jj");
    c.round();
    assert_eq!(c.app.panels[0].cursor, 3);
    // one that was there before a slow draw
    let mut c = console("mdir");
    c.dirty = true;
    c.arrives("\\");
    c.round();
    assert!(c.app.leader.is_some());
}

/// The last piece may be one key, and too late: not the user's all the same.
#[test]
fn a_key_that_comes_after_the_wait_does_not_end_the_check() {
    let mut c = console("vim");
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    c.app.incoming.kind_of = Arc::new(move |_| {
        let _ = wait.lock().unwrap().recv();
        Some(SrcKind::File)
    });
    c.arrives(PATH);
    for _ in 0..10 {
        if !c.app.drop_is_checked() {
            c.round();
            advance(60);
        }
    }
    assert!(c.app.drop_is_checked());
    c.arrives("d");
    c.round();
    assert!(c.app.drop_is_checked());
    assert!(c.untouched() && c.app.dialog.is_none());
    // the user's own does, once all is drawn
    advance(1000);
    c.round();
    c.round();
    c.arrives("j");
    c.round();
    assert!(!c.app.drop_is_checked());
    drop(release);
}

#[test]
fn what_opens_meanwhile_does_not_get_the_path() {
    let mut c = console("mdir");
    c.arrives(PATH);
    c.round();
    press(&mut c.app, KeyCode::F(8));
    let asked = |c: &Console| matches!(c.app.dialog, Some((_, PendingAction::Trash { .. })));
    assert!(asked(&c));
    c.settles();
    assert!(asked(&c), "it is still there");
    assert_eq!(c.asked.lock().unwrap().len(), 0);
    let status = c.app.status.as_deref().unwrap();
    assert!(status.contains("먼저 열린 창"), "{status}");
}

#[test]
fn where_a_text_is_typed_a_path_is_text() {
    let mut c = console("mdir");
    c.arrives(":");
    c.round();
    c.arrives(PATH);
    c.round();
    assert_eq!(c.line(), Some(PATH));
}

#[test]
fn a_click_ends_the_wait_for_the_rest() {
    let mut c = console("mdir");
    c.arrives(r"D:\n");
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    c.waiting.borrow_mut().push_back(Event::Mouse(click));
    c.round();
    assert!(!c.app.drop_is_awaited());
    assert!(c.waiting.borrow().is_empty());
    assert_eq!(c.line(), Some(r"\n"), "typed, as before the click");
}

/// Nor does its question get an answer from a text that is no path after all:
/// that is typed, as a paste.
#[test]
fn a_question_that_opens_meanwhile_is_not_answered() {
    for text in [r"C:\..\yes", r"C:\Users\..\day Y"] {
        let mut c = console("vim");
        c.arrives(text);
        c.round();
        assert!(c.app.drop_is_awaited());
        press(&mut c.app, KeyCode::F(8));
        c.settles();
        assert_eq!(c.asked.lock().unwrap().len(), 0, "no path: {text}");
        assert!(
            matches!(c.app.dialog, Some((_, PendingAction::Trash { .. }))),
            "{text}"
        );
        let status = c.app.status.as_deref().unwrap_or_default();
        assert!(status.contains("한꺼번에"), "{text}: {status}");
        wait_idle(&mut c.app);
        assert!(c.fake.trashed.lock().unwrap().is_empty());
    }
}

/// What was read before a program had the terminal is not typed after it.
#[test]
fn a_program_in_between_drops_what_was_held_back() {
    let mut c = console("mdir");
    let idle = c.app.next_look();
    c.arrives(PATH);
    c.round();
    assert!(c.app.next_look() < idle);
    c.app.terminal_returned();
    c.settles();
    assert!(c.untouched() && c.app.dialog.is_none());
    assert_eq!(c.app.next_look(), idle);
}

#[test]
fn only_a_terminal_without_a_word_for_a_paste_holds_keys_back() {
    let (_t, app) = fixture();
    assert_eq!(app.incoming.bare, cfg!(windows));
}

/// Real files, as far as the job that copies them.
#[cfg(windows)]
#[test]
fn a_dropped_file_is_copied() {
    let mut c = console("mdir");
    c.app.incoming.kind_of = Arc::new(SrcKind::now);
    let from = tempfile::tempdir().unwrap();
    let file = from.path().join("한글 it's.txt");
    fs::write(&file, "dropped").unwrap();
    c.arrives(&format!("\"{}\"", file.display()));
    c.settles();
    assert!(c.asks(), "{:?}", c.app.status);
    advance(1000);
    press(&mut c.app, KeyCode::Char('c'));
    wait_job(&mut c.app);
    let to = c.app.panels[0].cwd.join("한글 it's.txt");
    assert_eq!(fs::read_to_string(to).unwrap(), "dropped");
}

/// HDIR-511: a key and its release that come at once are one key, and the
/// release is handled after it: a red question takes the Enter.
#[test]
fn a_key_that_comes_with_its_release_answers_a_red_question() {
    let mut c = console("mdir");
    c.presses(KeyCode::F(8), KeyModifiers::SHIFT);
    c.settles();
    assert!(matches!(
        c.app.dialog,
        Some((_, PendingAction::DeletePermanent { .. }))
    ));
    wait_idle(&mut c.app);
    // (a worker of its own looks at what is to be deleted)
    let start = Instant::now();
    while !c.app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "never ready");
        c.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    advance(1_000);
    c.presses(KeyCode::Left, KeyModifiers::NONE);
    c.settles();
    advance(1_000);
    c.presses(KeyCode::Enter, KeyModifiers::NONE);
    c.settles();
    assert!(c.app.dialog.is_none(), "{:?}", c.app.status);
    wait_idle(&mut c.app);
    assert!(!c._tmp.path().join("f.txt").exists());
}
