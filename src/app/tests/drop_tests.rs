//! HDIR-473: files from another program, pasted as paths or dropped.

use super::*;
use crate::burst::Filter;
use crate::dropin;
use ratatui::crossterm::event::Event;
use std::cell::RefCell;
use std::collections::VecDeque;

/// `p` as a terminal pastes a dropped file.
fn quoted(p: &Path) -> String {
    let p = p.to_str().unwrap();
    match cfg!(windows) {
        true => format!("\"{p}\""),
        false => format!("'{}'", p.replace('\'', r"'\''")),
    }
}

/// The job fixture, and a folder elsewhere with files to drop. The clock
/// stands still: a check is given up after a while, which a loaded machine
/// must not reach by itself.
fn env() -> (TempDir, App, Vec<PathBuf>) {
    let (t, mut app) = fixture_job();
    app.mono = super::job_window::fake_mono;
    let from = t.path().join("from");
    fs::create_dir(&from).unwrap();
    let files: Vec<PathBuf> = ["one two.txt", "한글 it's.txt"]
        .iter()
        .map(|n| from.join(n))
        .collect();
    for f in &files {
        fs::write(f, "dropped").unwrap();
    }
    (t, app, files)
}

fn checked(app: &mut App) {
    let start = Instant::now();
    while app.drop_is_checked() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn paste(app: &mut App, text: &str) {
    app.handle_event(Event::Paste(text.to_string()));
    checked(app);
}

fn paste_files(app: &mut App, files: &[PathBuf]) {
    let text: Vec<String> = files.iter().map(|f| quoted(f)).collect();
    paste(app, &format!("{} ", text.join(" ")));
}

fn asks(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::Dropped { .. })))
}

#[test]
fn pasted_paths_ask_and_copy_into_the_active_panel() {
    let (_t, mut app, files) = env();
    paste_files(&mut app, &files);
    assert!(asks(&app));
    assert_eq!(app.take_replay(), [], "it is no typing");
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
    for f in &files {
        let to = app.panels[0].cwd.join(f.file_name().unwrap());
        assert_eq!(fs::read_to_string(to).unwrap(), "dropped");
        assert!(f.exists(), "a copy");
    }
    assert!(!app.panels[1].cwd.join("one two.txt").exists());
}

#[test]
fn a_drop_onto_the_window_can_move_into_the_right_panel() {
    let (_t, mut app, files) = env();
    app.active = 1;
    app.dropped_files(files.clone());
    checked(&mut app);
    assert!(asks(&app));
    press(&mut app, KeyCode::Char('m'));
    wait_job(&mut app);
    for f in &files {
        assert!(app.panels[1].cwd.join(f.file_name().unwrap()).exists());
        assert!(!f.exists(), "moved");
    }
}

#[test]
fn cancel_does_nothing() {
    for key in [KeyCode::Esc, KeyCode::Char('n')] {
        let (_t, mut app, files) = env();
        paste_files(&mut app, &files);
        press(&mut app, key);
        assert!(app.dialog.is_none());
        assert!(app.job.is_none());
        assert!(!app.panels[0].cwd.join("one two.txt").exists());
        assert!(files.iter().all(|f| f.exists()));
    }
}

/// The question opens by itself: a key that was on its way is no answer.
#[test]
fn a_key_right_after_the_question_opened_starts_nothing() {
    for key in [KeyCode::Enter, KeyCode::Char('c'), KeyCode::Char('m')] {
        let (_t, mut app, files) = env();
        app.ask_guard = Duration::from_millis(400);
        paste_files(&mut app, &files);
        press(&mut app, key);
        assert!(asks(&app) && app.job.is_none(), "{key:?} at once");
        assert!(app.status.is_some(), "{key:?}: it says so");
        // who types on goes on typing
        super::job_window::advance(399);
        press(&mut app, key);
        super::job_window::advance(399);
        press(&mut app, key);
        assert!(asks(&app) && app.job.is_none(), "{key:?} typed on");
        super::job_window::advance(400);
        press(&mut app, key);
        assert!(!asks(&app), "{key:?} after a rest");
        wait_job(&mut app);
        let first = files[0].file_name().unwrap();
        assert!(app.panels[0].cwd.join(first).exists(), "{key:?}");
    }
}

#[test]
fn esc_closes_the_question_at_once() {
    let (_t, mut app, files) = env();
    app.ask_guard = Duration::from_millis(400);
    paste_files(&mut app, &files);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.job.is_none());
}

/// Who closes the box about a Hangul letter has not seen the question yet.
#[test]
fn closing_the_hangul_box_does_not_answer_the_question_below_it() {
    let (_t, mut app, files) = env();
    app.ask_guard = Duration::from_millis(400);
    paste_files(&mut app, &files);
    super::job_window::advance(1_000);
    press(&mut app, KeyCode::Char('ㅊ'));
    assert!(app.hangul_notice.is_some());
    super::job_window::advance(1_000);
    press(&mut app, KeyCode::Enter);
    assert!(app.hangul_notice.is_none());
    press(&mut app, KeyCode::Char('c'));
    assert!(asks(&app) && app.job.is_none());
}

#[test]
fn a_paste_that_is_not_all_paths_is_the_keys_it_was() {
    let (t, mut app, files) = env();
    for text in [
        "q".to_string(),
        format!("{} and more", quoted(&files[0])),
        quoted(&t.path().join("no such")),
        format!("{} {}", quoted(&files[0]), quoted(&t.path().join("no"))),
    ] {
        paste(&mut app, &text);
        assert_eq!(app.take_replay(), dropin::keys(&text), "{text}");
        assert!(app.dialog.is_none(), "nothing is done with it here");
        assert!(app.running);
    }
}

#[test]
fn where_something_is_typed_a_paste_is_not_looked_at() {
    let (_t, mut app, files) = env();
    press(&mut app, KeyCode::F(7));
    assert!(!app.takes_drop());
    let text = quoted(&files[0]);
    paste(&mut app, &text);
    assert_eq!(app.take_replay(), dropin::keys(&text));
    app.dropped_files(files.clone());
    assert!(!app.drop_is_checked());
    assert!(app.status.is_some(), "it says why not");
    assert!(matches!(app.dialog, Some((_, PendingAction::Mkdir { .. }))));
}

#[test]
fn a_key_before_the_answer_ends_the_question() {
    let (_t, mut app, files) = env();
    app.handle_event(Event::Paste(quoted(&files[0])));
    press(&mut app, KeyCode::Down);
    assert!(!app.drop_is_checked());
    app.tick();
    assert!(app.dialog.is_none());
}

#[test]
fn panels_that_moved_on_take_nothing() {
    let (t, mut app, files) = env();
    paste_files(&mut app, &files);
    app.go_local_dir(0, t.path().to_path_buf());
    let start = Instant::now();
    while app.panels[0].loading.is_some() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    press(&mut app, KeyCode::Char('c'));
    assert!(app.job.is_none());
    assert!(!t.path().join("one two.txt").exists());
}

#[test]
fn two_files_of_one_name_are_not_dropped_together() {
    let (t, mut app, files) = env();
    let other = t.path().join("one two.txt");
    fs::write(&other, "x").unwrap();
    app.dropped_files(vec![files[0].clone(), other]);
    checked(&mut app);
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().unwrap().contains("one two.txt"));
}

#[cfg(unix)]
#[test]
fn a_server_panel_takes_no_drop() {
    let (_t, mut app, _ssh) = super::ssh_panels::env();
    app.mono = super::job_window::fake_mono;
    super::ssh_panels::connect_prod(&mut app);
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("a b");
    fs::write(&file, "x").unwrap();
    paste_files(&mut app, std::slice::from_ref(&file));
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().unwrap().contains("원격"));
    assert_eq!(app.take_replay(), [], "not typed either");
}

#[test]
fn keys_that_come_with_the_paste_answer_nothing() {
    let answers = [
        KeyCode::Enter,
        KeyCode::Char('c'),
        KeyCode::Char('m'),
        KeyCode::Char('y'),
    ];
    for code in answers {
        let (_t, mut app, files) = env();
        app.handle_event(Event::Paste(format!("{}\r", quoted(&files[0]))));
        // in the same burst, before the question is there
        app.burst = true;
        press(&mut app, code);
        app.burst = false;
        checked(&mut app);
        assert!(asks(&app), "{code:?} before it");
        // and waiting in the terminal when it is drawn
        app.burst = true;
        press(&mut app, code);
        app.burst = false;
        assert!(asks(&app), "{code:?} after it");
        assert!(app.job.is_none());
        assert!(!app.panels[0].cwd.join("one two.txt").exists());
        // the user's own key answers
        press(&mut app, KeyCode::Char('c'));
        wait_job(&mut app);
        assert!(app.panels[0].cwd.join("one two.txt").exists());
        assert!(files[0].exists(), "Enter and c copy");
    }
}

#[test]
fn keys_that_came_with_a_paste_that_is_no_drop_follow_it() {
    let (t, mut app, _files) = env();
    let text = quoted(&t.path().join("no such"));
    app.handle_event(Event::Paste(text.clone()));
    app.burst = true;
    press(&mut app, KeyCode::Char('x'));
    app.burst = false;
    checked(&mut app);
    let mut want = dropin::keys(&text);
    want.push(Event::Key(key(KeyCode::Char('x'), KeyEventKind::Press)));
    assert_eq!(app.take_replay(), want);
}

#[test]
fn a_share_that_does_not_answer_holds_nothing_up() {
    let (_t, mut app, files) = env();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    app.incoming.kind_of = Arc::new(move |p| {
        let _ = wait.lock().unwrap().recv();
        SrcKind::now(p)
    });
    app.handle_event(Event::Paste(quoted(&files[0])));
    assert!(!app.tick() || app.dialog.is_none());
    assert!(app.drop_is_checked());
    // the panel goes on working
    let before = app.panels[0].cursor;
    press(&mut app, KeyCode::Down);
    assert_ne!(app.panels[0].cursor, before);
    assert!(!app.drop_is_checked());
    assert!(app.status.is_some(), "it says the paste is let go");
    drop(release);
}

/// The keys a paste turned out to be go back in, as the loop does it.
fn feed_replay(app: &mut App) {
    for event in app.take_replay() {
        app.handle_event(event);
    }
}

#[test]
fn a_replayed_paste_does_what_the_keys_did() {
    // Tab goes to the other panel, `:` opens the command line, which the
    // rest is typed into
    let text = "\t:cd 한글 'A'";
    let (_a, mut typed) = fixture();
    for event in dropin::keys(text) {
        typed.handle_event(event);
    }
    let (_b, mut pasted) = fixture();
    pasted.handle_event(Event::Paste(text.to_string()));
    feed_replay(&mut pasted);
    for app in [&typed, &pasted] {
        assert_eq!(app.active, 1);
        let line = app.cmdline.as_ref().map(|c| c.value.as_str());
        assert_eq!(line, Some("cd 한글 'A'"));
    }
    assert_eq!(pasted.status, typed.status);
}

/// The terminal hands a paste over in one piece only on a panel: where text
/// is typed it comes as keys, as before.
#[test]
fn only_a_panel_asks_the_terminal_for_whole_pastes() {
    let (_t, mut app) = fixture();
    assert!(app.takes_drop());
    assert!(
        !app.wants_paste(),
        "the window's paste key is not for panels"
    );
    let opens: [(KeyCode, &str); 3] = [
        (KeyCode::F(7), "a dialog"),
        (KeyCode::Char(':'), "the command line"),
        (KeyCode::F(1), "the help"),
    ];
    for (code, what) in opens {
        press(&mut app, code);
        assert!(!app.takes_drop(), "{what}");
        press(&mut app, KeyCode::Esc);
        assert!(app.takes_drop(), "{what} closed");
    }
    press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    assert!(app.filter_input.is_some(), "the quick filter");
    assert!(!app.takes_drop(), "the quick filter");
}

#[test]
fn what_already_lies_in_the_folder_is_not_dropped_onto_itself() {
    let (_t, mut app, _files) = env();
    let own = app.panels[0].cwd.join("a.txt");
    paste_files(&mut app, std::slice::from_ref(&own));
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(app.status.as_deref().unwrap().contains("이미"));
    assert_eq!(app.take_replay(), [], "it was a drop all the same");
    assert_eq!(fs::read_to_string(own).unwrap(), "A");
}

#[test]
fn a_folder_is_not_dropped_into_itself() {
    let (t, mut app, _files) = env();
    let outer = t.path().join("outer");
    fs::create_dir_all(outer.join("inner")).unwrap();
    for into in [outer.clone(), outer.join("inner")] {
        app.go_local_dir(0, into);
        let start = Instant::now();
        while app.panels[0].loading.is_some() {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30));
        }
        app.status = None;
        app.dropped_files(vec![outer.clone()]);
        checked(&mut app);
        assert!(app.dialog.is_none() && app.job.is_none());
        assert!(app.status.as_deref().unwrap().contains("자신"));
    }
}

#[test]
fn the_trash_view_takes_no_drop() {
    let (_t, mut app, _fake) = fixture_trash();
    app.mono = super::job_window::fake_mono;
    enter_trash(&mut app);
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("a b");
    fs::write(&file, "x").unwrap();
    paste_files(&mut app, std::slice::from_ref(&file));
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().unwrap().contains("휴지통"));
}

#[test]
fn enter_alone_copies() {
    let (_t, mut app, files) = env();
    paste_files(&mut app, &files[..1]);
    assert!(asks(&app));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(app.panels[0].cwd.join("one two.txt").exists());
    assert!(files[0].exists(), "a copy, not a move");
}

#[test]
fn a_held_key_does_not_answer_the_question() {
    let (_t, mut app, files) = env();
    paste_files(&mut app, &files[..1]);
    for code in [KeyCode::Enter, KeyCode::Char('c'), KeyCode::Char('m')] {
        app.handle_key(key(code, KeyEventKind::Repeat));
        assert!(asks(&app), "{code:?}");
        assert!(app.job.is_none());
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
}

/// Checks that wait until told, counted.
fn stuck(app: &mut App) -> (std::sync::mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    app.incoming.kind_of = Arc::new(move |p| {
        count.fetch_add(1, Ordering::SeqCst);
        // (one message lets one check go; a dropped sender lets all)
        let _ = wait.lock().unwrap().recv();
        SrcKind::now(p)
    });
    (release, asked)
}

#[test]
fn a_check_that_takes_too_long_says_so_and_is_given_up() {
    let (_t, mut app, files) = env();
    let idle = app.next_look();
    let (release, asked) = stuck(&mut app);
    app.handle_event(Event::Paste(quoted(&files[0])));
    assert!(app.next_look() < idle);
    app.status = None;
    super::job_window::advance(900);
    app.tick();
    assert!(app.status.is_none(), "not yet worth a word");
    super::job_window::advance(200);
    app.tick();
    assert!(app.status.as_deref().unwrap().contains("확인 중"));
    super::job_window::advance(4000);
    app.tick();
    assert!(app.status.as_deref().unwrap().contains("무시"));
    assert!(!app.drop_is_checked());
    assert_eq!(app.next_look(), idle, "no more quick looks");
    assert_eq!(app.take_replay(), [], "it is not typed");
    // the worker is still out: no second one is sent after it
    app.status = None;
    app.handle_event(Event::Paste(quoted(&files[1])));
    assert!(!app.drop_is_checked());
    assert!(app.status.as_deref().unwrap().contains("멈춰"));
    app.status = None;
    app.dropped_files(files.clone());
    assert!(app.status.as_deref().unwrap().contains("멈춰"));
    // (the clock is made up: the worker may not have run at all yet)
    let start = Instant::now();
    while asked.load(Ordering::SeqCst) == 0 {
        assert!(start.elapsed() < Duration::from_secs(30), "no worker");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    drop(release);
    let start = Instant::now();
    while !app.takes_new_check() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    paste_files(&mut app, &files[..1]);
    assert!(asks(&app), "and works again once it is back");
}

#[test]
fn a_second_drop_while_one_is_checked_loses_nothing_of_the_first() {
    for second in ["files", "text", "drop"] {
        let (_t, mut app, files) = env();
        let (release, _) = stuck(&mut app);
        app.handle_event(Event::Paste(quoted(&files[0])));
        app.status = None;
        match second {
            "files" => drop(app.handle_event(Event::Paste(quoted(&files[1])))),
            "text" => drop(app.handle_event(Event::Paste("q".into()))),
            _ => app.dropped_files(vec![files[1].clone()]),
        }
        assert!(app.status.as_deref().unwrap().contains("아직"), "{second}");
        assert_eq!(app.take_replay(), [], "{second}");
        drop(release);
        checked(&mut app);
        let Some((_, PendingAction::Dropped { files: asked, .. })) = &app.dialog else {
            panic!("{second}: the first one is not asked about");
        };
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, files[0]);
    }
}

#[test]
fn the_loop_reads_the_keys_of_a_paste_next() {
    let (_t, mut app) = fixture();
    let filter = RefCell::new(Filter::<Event>::default());
    let source = RefCell::new(VecDeque::from([Event::Paste("\t:ab".into())]));
    let mut poll = || {
        filter.borrow_mut().poll(
            &mut || Ok(!source.borrow().is_empty()),
            &mut || Ok(source.borrow_mut().pop_front().unwrap()),
            &|_| false,
        )
    };
    let at = Instant::now();
    crate::burst::drain(
        false,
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
    assert_eq!(app.active, 1);
    let line = app.cmdline.as_ref().map(|c| c.value.as_str());
    assert_eq!(line, Some("ab"));
}

#[test]
fn the_loop_gets_the_keys_of_a_late_answer_from_its_tick() {
    let (t, mut app, _files) = env();
    let text = quoted(&t.path().join("no such"));
    app.handle_event(Event::Paste(text.clone()));
    let filter = RefCell::new(Filter::<Event>::default());
    let start = Instant::now();
    while app.drop_is_checked() {
        app.tick_for(&filter);
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut got = Vec::new();
    let mut none = || Ok(false);
    let mut never = || -> std::io::Result<Event> { panic!("nothing is there") };
    let mut filter = filter.borrow_mut();
    while filter.poll(&mut none, &mut never, &|_| false).unwrap() {
        got.push(filter.read(&mut never).unwrap());
    }
    assert_eq!(got, dropin::keys(&text));
}

/// A check let go early is not yet known to be stuck.
#[test]
fn a_worker_still_out_is_called_stuck_only_after_the_wait() {
    let (_t, mut app, files) = env();
    let (release, _) = stuck(&mut app);
    app.handle_event(Event::Paste(quoted(&files[0])));
    press(&mut app, KeyCode::Down);
    assert!(!app.drop_is_checked());
    for (wait, word) in [(0, "아직"), (4900, "아직"), (200, "멈춰")] {
        super::job_window::advance(wait);
        app.status = None;
        app.dropped_files(files.clone());
        let status = app.status.as_deref().unwrap();
        assert!(status.contains(word), "{wait}: {status}");
    }
    drop(release);
}

/// "Checking" is taken back with the answer, another message is not.
#[test]
fn an_answer_takes_back_only_its_own_word() {
    for other in [None, Some("다른 알림")] {
        let (t, mut app, _files) = env();
        let (release, _) = stuck(&mut app);
        app.handle_event(Event::Paste(quoted(&t.path().join("no such"))));
        super::job_window::advance(1100);
        app.tick();
        assert!(app.status.as_deref().unwrap().contains("확인 중"));
        if let Some(other) = other {
            app.status = Some(other.into());
        }
        drop(release);
        checked(&mut app);
        assert_eq!(app.status.as_deref(), other);
    }
}

/// Esc for paths that are still looked for is not for the filter too.
#[test]
fn esc_lets_a_drop_go_and_leaves_the_filter() {
    let (_t, mut app, files) = env();
    app.panels[0].set_filter("a");
    let (_hold, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    app.incoming.kind_of = Arc::new(move |p| {
        let _ = wait.lock().unwrap().recv();
        SrcKind::now(p)
    });
    app.handle_event(Event::Paste(quoted(&files[0])));
    assert!(app.drop_is_checked());
    assert_eq!(app.clear_keys(), (None, None));
    super::job_window::advance(5_000);
    press(&mut app, KeyCode::Esc);
    assert!(!app.drop_is_checked());
    assert_eq!(app.panels[0].filter(), Some("a"));
    super::job_window::advance(5_000);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.panels[0].filter(), None);
}
