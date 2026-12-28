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

/// Nothing is read while the screen is drawn, however long that takes.
#[test]
fn the_time_a_drawing_takes_does_not_end_a_paste() {
    let (_t, mut app, fake) = on_a_file("vim");
    arrive(&mut app, dropin::keys("dxx"));
    app.drawing_took(Duration::from_millis(300));
    advance(350);
    typed(&mut app, KeyCode::Char('y'));
    assert!(trash_asked(&app));
    assert_eq!(trashed(&mut app, &fake), 0);
    answered_later(&mut app, &fake);
}

/// Not even with Cancel, which would close it without a word.
#[test]
fn a_red_question_stays_open_under_a_paste() {
    for text in ["y\r", "\t\r", "x\r"] {
        let (t, mut app, _fake) = on_a_file("mdir");
        app.panel_action(Action::DeletePermanent);
        assert!(app.dialog.is_some());
        advance(1000);
        arrive(&mut app, dropin::keys(text));
        assert!(app.dialog.is_some() && said(&app), "{text:?}");
        advance(1000);
        typed(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none(), "{text:?}: Cancel was highlighted");
        wait_idle(&mut app);
        assert!(t.path().join("f.txt").exists(), "{text:?}");
    }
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
    // nor did it choose the button for the user's own Enter
    let button = |app: &App| pasted_glue::button(&app.dialog.as_ref().unwrap().0);
    assert_eq!(button(&app), Some(0), "Cancel");
    advance(100);
    typed(&mut app, KeyCode::Tab);
    assert_eq!(button(&app), Some(1));
    typed(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(trashed(&mut app, &fake), 1);
}

/// Starts nothing: what it was asked for is written down.
#[derive(Default)]
struct Programs(Mutex<Vec<String>>);

impl crate::launcher::Launcher for Programs {
    fn run(&self, argv: &[OsString], _: &Path) -> Result<(), String> {
        self.spawn_detached(argv, Path::new(""))
    }
    fn spawn_detached(&self, argv: &[OsString], _: &Path) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("{argv:?}"));
        Ok(())
    }
    fn open_console(&self, program: &Path, _: &Path) -> Result<(), String> {
        self.spawn_detached(&[program.into()], Path::new(""))
    }
    fn wait_key(&self) {}
}

/// `left` with the cursor on `f.txt`, `right` in the other panel, both in one
/// folder of the test's own. Nothing here can start a program.
struct Two {
    tmp: TempDir,
    app: App,
    programs: Arc<Programs>,
}

fn two(preset: &str) -> Two {
    let tmp = tempfile::tempdir().unwrap();
    let (left, right) = (tmp.path().join("left"), tmp.path().join("right"));
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir(&right).unwrap();
    fs::write(left.join("f.txt"), "f").unwrap();
    let mut app = App::with_trash(left, right, Arc::new(FakeTrash::new()));
    let programs = Arc::new(Programs::default());
    app.launcher = programs.clone();
    app.shell_start = Arc::new(|_| Err("no shell here".into()));
    app.editor_vars = (None, Some("ed".into()));
    app.mono = fake_mono;
    app.settings.keymap = crate::keymap::Keymap::preset(preset).unwrap();
    cursor_to(&mut app, "f.txt");
    Two { tmp, app, programs }
}

/// Until nothing works in the background.
fn settle_all(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        let reads = app.probe.is_some() || app.panels.iter().any(|p| p.loading.is_some());
        if app.job.is_none() && app.task.is_none() && !reads {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Every name below the test's folder.
fn names(t: &Two) -> Vec<String> {
    let mut out = Vec::new();
    let mut left = vec![t.tmp.path().to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(t.tmp.path()).unwrap();
            out.push(name.to_string_lossy().replace('\\', "/"));
            if path.is_dir() {
                left.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Nothing runs, and nothing waits for the terminal.
fn nothing_started(t: &Two) -> bool {
    let app = &t.app;
    let waits = app.pending_shell.is_some()
        || app.pending_edit.is_some()
        || app.pending_run.is_some()
        || app.pending_monitor.is_some();
    !waits && app.shell_pane.is_none() && t.programs.0.lock().unwrap().is_empty()
}

fn input_text(app: &App) -> Option<&str> {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => Some(value),
        _ => None,
    }
}

#[test]
fn a_question_for_a_name_opened_by_a_paste_takes_no_enter_from_it() {
    let long = format!("r{}\r", "x".repeat(70));
    // rename, move, copy, a new folder
    for text in [
        "readme\r",
        "my.txt\r",
        "yes\r",
        "abc\r",
        "r\r",
        "r1\r2\r",
        long.as_str(),
    ] {
        let mut t = two("vim");
        let before = names(&t);
        arrive(&mut t.app, dropin::keys(text));
        assert!(input_text(&t.app).is_some(), "{text}");
        assert!(said(&t.app), "{text}: {:?}", t.app.status);
        // the end of the same paste, a little later
        advance(99);
        typed(&mut t.app, KeyCode::Enter);
        assert!(input_text(&t.app).is_some(), "{text}");
        settle_all(&mut t.app);
        assert_eq!(names(&t), before, "{text}");
        assert!(nothing_started(&t), "{text}");
    }
    // the user's own Enter is taken
    let mut t = two("vim");
    arrive(&mut t.app, dropin::keys("readme\r"));
    advance(100);
    typed(&mut t.app, KeyCode::Enter);
    assert!(t.app.dialog.is_none());
    settle_all(&mut t.app);
    assert!(!names(&t).contains(&"left/f.txt".to_string()));
}

#[test]
fn a_command_line_opened_by_a_paste_runs_nothing_of_it() {
    for preset in PRESETS {
        for text in ["note: true\r", ":true\r", ":true\rtrue\r"] {
            let mut t = two(preset);
            arrive(&mut t.app, dropin::keys(text));
            assert!(t.app.cmdline.is_some(), "{preset} {text:?}");
            assert!(said(&t.app), "{preset} {text:?}: {:?}", t.app.status);
            assert!(nothing_started(&t), "{preset} {text:?}");
        }
        // what was typed is there, and the user's own Enter runs it
        let mut t = two(preset);
        arrive(&mut t.app, dropin::keys("note: true\r"));
        advance(100);
        typed(&mut t.app, KeyCode::Enter);
        let job = t.app.pending_shell.take().unwrap();
        assert_eq!(job.cmd.as_deref(), Some("true"), "{preset}");
    }
}

/// So that a name with a line break in it needs no Enter of its own.
#[test]
fn a_field_that_was_open_takes_the_enter_of_a_paste() {
    for preset in PRESETS {
        let mut t = two(preset);
        typed(&mut t.app, KeyCode::Char(':'));
        arrive(&mut t.app, dropin::keys("true\r"));
        let job = t.app.pending_shell.take().unwrap();
        assert_eq!(job.cmd.as_deref(), Some("true"), "{preset}");
        let mut t = two(preset);
        typed(&mut t.app, KeyCode::F(7));
        arrive(&mut t.app, dropin::keys("new\r"));
        assert!(t.app.dialog.is_none());
        settle_all(&mut t.app);
        assert!(names(&t).contains(&"left/new".to_string()), "{preset}");
    }
}

/// The Enter for the first field is the last one: the paste opens the next.
#[test]
fn a_second_field_of_the_same_paste_takes_no_enter() {
    for preset in PRESETS {
        let mut t = two(preset);
        typed(&mut t.app, KeyCode::Char(':'));
        arrive(&mut t.app, dropin::keys("cd sub\r:true\r"));
        settle_all(&mut t.app);
        assert!(t.app.panels[0].cwd.ends_with("sub"), "{preset}");
        assert!(t.app.cmdline.is_some() && nothing_started(&t), "{preset}");
        // one question that asks the next at once: a name, then a text
        let mut t = two(preset);
        arrive(
            &mut t.app,
            vec![Event::Key(KeyEvent::new(KeyCode::F(7), KeyModifiers::ALT))],
        );
        assert!(input_text(&t.app).is_some(), "{preset}");
        arrive(&mut t.app, dropin::keys("*\rabc\r"));
        assert_eq!(input_text(&t.app), Some("abc"), "{preset}");
        assert!(said(&t.app), "{preset}");
    }
}

#[test]
fn the_window_for_many_names_opened_with_other_keys_takes_no_enter_from_them() {
    let ctrl_r = Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    let mut rest = dropin::keys("x\r");
    let mut t = two("mdir");
    let before = names(&t);
    let mut all = vec![ctrl_r.clone()];
    all.append(&mut rest);
    arrive(&mut t.app, all);
    assert!(t.app.rename.is_some() && said(&t.app));
    settle_all(&mut t.app);
    assert_eq!(names(&t), before);
    // opened before, it takes it
    let mut t = two("mdir");
    arrive(&mut t.app, vec![ctrl_r]);
    arrive(&mut t.app, dropin::keys("x\r"));
    assert!(t.app.rename.is_none());
    settle_all(&mut t.app);
    assert_ne!(names(&t), before);
}

#[test]
fn a_paste_undoes_nothing() {
    let mut t = two("vim");
    let left = t.tmp.path().join("left");
    t.app.undo.push(UndoOp::Rename {
        from: left.join("old.txt"),
        to: left.join("f.txt"),
        marks: Default::default(),
    });
    arrive(&mut t.app, dropin::keys("bug"));
    assert!(said(&t.app));
    settle_all(&mut t.app);
    assert!(left.join("f.txt").exists() && t.app.undo.len() == 1);
    advance(100);
    typed(&mut t.app, KeyCode::Char('u'));
    settle_all(&mut t.app);
    assert!(left.join("old.txt").exists());
}

#[test]
fn a_paste_does_not_quit_where_quitting_asks_nothing() {
    for preset in PRESETS {
        let mut t = two(preset);
        t.app.settings.confirm_quit = false;
        for text in ["quit", "xq"] {
            arrive(&mut t.app, dropin::keys(text));
            assert!(t.app.running, "{preset} {text}");
            t.app.dialog = None;
        }
        // text is text, whatever a `q` means elsewhere
        advance(100);
        typed(&mut t.app, KeyCode::F(7));
        arrive(&mut t.app, dropin::keys("quay q"));
        assert_eq!(input_text(&t.app), Some("quay q"), "{preset}");
        advance(100);
        typed(&mut t.app, KeyCode::Char('q'));
        assert_eq!(input_text(&t.app), Some("quay qq"), "{preset}");
        typed(&mut t.app, KeyCode::Esc);
        typed(&mut t.app, KeyCode::Char('q'));
        assert!(!t.app.running, "{preset}");
    }
}

/// What is left of the paste would be typed into that program.
#[test]
fn a_paste_starts_no_program() {
    for preset in PRESETS {
        // the shell, the shell in a panel, the editor
        for text in ["\\!", "\\;", "\\e", "xe"] {
            let mut t = two(preset);
            arrive(&mut t.app, dropin::keys(text));
            assert!(nothing_started(&t), "{preset} {text}");
            if text != "xe" || preset == "vim" {
                assert!(said(&t.app), "{preset} {text}: {:?}", t.app.status);
            }
        }
        for action in [
            Action::SystemMonitor,
            Action::OpenIde,
            Action::OpenTerminal,
            Action::EditConfig,
            Action::ToggleExec,
        ] {
            // (Windows has none, and says that)
            if cfg!(windows) && action == Action::ToggleExec {
                continue;
            }
            let mut t = two(preset);
            t.app.config_dir = Some(t.tmp.path().join("right"));
            t.app.burst = true;
            t.app.panel_action(action);
            let quiet = nothing_started(&t) && t.app.perm.is_none();
            assert!(quiet && said(&t.app), "{preset} {action:?}");
        }
    }
    let mut t = two("vim");
    typed(&mut t.app, KeyCode::Char('e'));
    assert!(t.app.pending_edit.is_some());
}

/// The answer whether it is a text comes after the key.
#[test]
fn a_pasted_enter_opens_a_file_in_the_viewer_only() {
    for text in [true, false] {
        let mut t = two("mdir");
        t.app.text_probe = Arc::new(move |_| Ok(text));
        arrive(&mut t.app, dropin::keys("x\r"));
        settle_all(&mut t.app);
        assert_eq!(t.app.viewer.is_some(), text);
        assert_eq!(said(&t.app), !text);
        assert!(nothing_started(&t));
    }
}
