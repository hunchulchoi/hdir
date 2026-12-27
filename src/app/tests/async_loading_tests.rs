//! What a tick brings: folders read on workers, disk space, the clock.

use super::*;

#[test]
fn tick_is_false_when_idle() {
    let (_t, mut app) = fixture_job();
    assert!(!app.tick());
    assert!(!app.tick());
}

#[test]
fn disk_space_arrives_after_the_listing_and_only_for_its_folder() {
    let (_t, mut app) = fixture();
    let gate = Arc::new(Mutex::new(()));
    let g = Arc::clone(&gate);
    app.loader = crate::loader::Loader::with_readers(
        Arc::new(crate::panel::read_listing),
        Arc::new(move |_| {
            drop(g.lock().unwrap());
            Some((5, 10))
        }),
    );
    let held = gate.lock().unwrap();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(
        app.panels[0].cwd,
        root.join("adir"),
        "listed without the space"
    );
    assert_eq!(app.panels[0].space, None);
    drop(held);
    let start = Instant::now();
    while app.panels[0].space.is_none() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.panels[0].space, Some((5, 10)));
}

#[test]
fn a_space_answer_for_an_earlier_visit_of_the_same_folder_is_dropped() {
    let (_t, mut app) = fixture();
    // each query waits for its own token
    let (go, tokens) = std::sync::mpsc::channel::<()>();
    let tokens = Mutex::new(tokens);
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let c = Arc::clone(&calls);
    app.loader = crate::loader::Loader::with_readers(
        Arc::new(crate::panel::read_listing),
        Arc::new(move |_| {
            let _ = entered_tx.lock().unwrap().send(());
            let _ = tokens.lock().unwrap().recv();
            let n = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            Some((n, n))
        }),
    );
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    // the worker holds the first query before the panel moves on
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    press(&mut app, KeyCode::Enter); // adir again
    settle(&mut app);
    let wait_calls = |n: u64| {
        let start = Instant::now();
        while calls.load(std::sync::atomic::Ordering::SeqCst) < n {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // the answer for the first visit of adir
    go.send(()).unwrap();
    wait_calls(1);
    app.tick();
    assert_eq!(app.panels[0].space, None, "it belonged to the first visit");
    // the answer for this visit
    go.send(()).unwrap();
    wait_calls(2);
    app.tick();
    assert_eq!(app.panels[0].space, Some((2, 2)));
}

#[test]
fn enter_dir_is_async_cwd_changes_after_tick() {
    let (tmp, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.panels[0].cwd, root);
    assert!(app.panels[0].loading.is_some());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    assert_eq!(name_at(&app, 0), "..");
    assert!(app.panels[0].loading.is_none());
    let _ = tmp;
}

#[test]
fn backspace_restores_focus_through_async_path() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // bdir
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    press(&mut app, KeyCode::Backspace);
    assert!(app.panels[0].loading.is_some());
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "bdir");
}

#[test]
fn other_panel_and_old_listing_usable_while_loading() {
    let (_t, mut app) = fixture();
    let gate = gate_loader(&mut app);
    let guard = gate.lock().unwrap();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.panels[0].loading.is_some());
    assert_eq!(app.status, None);
    // Old listing still navigable.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].cursor, 2);
    // Other panel fully usable.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[1].cursor, 2);
    assert!(app.panels[1].loading.is_none());
    assert!(!app.tick());
    assert_eq!(app.panels[0].cwd, root);
    drop(guard);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    assert_eq!(app.panels[1].cwd, root);
}

#[test]
fn second_enter_supersedes_first() {
    let (_t, mut app) = fixture();
    let gate = gate_loader(&mut app);
    let guard = gate.lock().unwrap();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Enter);
    let first = app.panels[0].loading.as_ref().unwrap().id;
    press(&mut app, KeyCode::Down); // bdir
    press(&mut app, KeyCode::Enter);
    let second = app.panels[0].loading.as_ref().unwrap().id;
    assert_ne!(first, second);
    drop(guard);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("bdir"));
}

#[test]
fn toggle_hidden_is_async() {
    let (_t, mut app) = fixture();
    press(&mut app, KeyCode::Char('.'));
    assert!(app.panels[0].loading.is_some());
    settle(&mut app);
    assert!(app.panels[0].entries.iter().any(|e| e.name == ".h"));
}

#[test]
fn load_failure_shows_error_status_and_keeps_cwd() {
    let (tmp, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Down);
    let gate = gate_loader(&mut app);
    let guard = gate.lock().unwrap();
    press(&mut app, KeyCode::Enter);
    fs::remove_dir_all(tmp.path().join("adir")).unwrap();
    drop(guard);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root);
    assert!(app.status.as_deref().is_some_and(|s| !s.is_empty()));
}

#[test]
fn the_classic_clock_redraws_once_its_minute_passes() {
    fn at_9() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(9 * 60)
    }
    fn at_9_30s() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(9 * 60 + 30)
    }
    fn at_10() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(10 * 60)
    }
    let (_t, mut app) = fixture_job();
    app.clock = at_9;
    assert!(!app.tick(), "nothing shown yet");
    draw_app(&mut app, 80, 24);
    app.clock = at_9_30s;
    assert!(!app.tick(), "same minute");
    app.clock = at_10;
    assert!(app.tick(), "the clock moved on");
    draw_app(&mut app, 80, 24);
    assert!(!app.tick());
    app.mode = crate::config::Mode::Dev;
    app.clock = at_9;
    assert!(!app.tick(), "Dev shows no clock");
}
