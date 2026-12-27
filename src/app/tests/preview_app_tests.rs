//! HDIR-15/16: the dev mode and its preview.

use super::*;

// ---- HDIR-16: modes ----

#[test]
fn ctrl_t_switches_layout_and_page_height() {
    let (_t, mut app) = fixture();
    let rows = draw_app(&mut app, 100, 30);
    assert_eq!(app.page_height, 24);
    assert!(!rows.iter().any(|r| r.starts_with("> ")));
    press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
    assert_eq!(app.mode, crate::config::Mode::Dev);
    let rows = draw_app(&mut app, 100, 30);
    assert_eq!(app.page_height, 16, "panels are shorter in Dev");
    assert!(rows[27].starts_with("> "), "{:?}", rows[27]);
    assert!(rows.iter().any(|r| r.contains("미리보기")));
    press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
    let rows = draw_app(&mut app, 100, 30);
    assert_eq!(app.page_height, 24);
    assert!(!rows.iter().any(|r| r.starts_with("> ")));
}

#[test]
fn page_down_follows_the_dev_page_height() {
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..80 {
        fs::write(tmp.path().join(format!("f{i:02}.txt")), "x").unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
    settle(&mut app);
    press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
    draw_app(&mut app, 100, 30);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.panels[0].cursor, 16);
}

#[test]
fn dev_preview_shows_the_cursor_entry_text() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("f.txt"), "hello preview\n둘째 줄\n").unwrap();
    cursor_to(&mut app, "f.txt");
    app.tick();
    assert!(app.preview_pending(), "computed on a worker, not inline");
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows.iter().any(|r| r.contains("읽는 중")), "{rows:?}");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 30);
    let pv: Vec<_> = rows[19..27].iter().map(|r| r.replace(' ', "")).collect();
    assert!(pv[0].contains("미리보기:f.txt"), "{pv:?}");
    assert!(pv[1].contains("hellopreview"), "{pv:?}");
    assert!(pv[2].contains("둘째줄"), "{pv:?}");
}

#[test]
fn classic_mode_computes_no_preview() {
    let (_t, mut app) = fixture();
    let log = counting_runner(&mut app);
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "f.txt");
    for _ in 0..5 {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(log.lock().unwrap().is_empty());
    assert!(!app.preview_pending());
}

#[test]
fn debounce_computes_only_the_latest_cursor_position() {
    let (_t, mut app) = dev_app();
    let log = counting_runner(&mut app);
    app.preview_debounce = Duration::from_millis(60);
    cursor_to(&mut app, "adir");
    app.tick();
    cursor_to(&mut app, "bdir");
    app.tick();
    cursor_to(&mut app, "f.txt");
    app.tick();
    assert!(
        log.lock().unwrap().is_empty(),
        "nothing before the debounce"
    );
    std::thread::sleep(Duration::from_millis(90));
    settle_preview(&mut app);
    assert_eq!(*log.lock().unwrap(), ["f.txt"]);
}

#[test]
fn stale_results_are_dropped_by_id() {
    let (_t, mut app) = dev_app();
    let gate = Arc::new(Mutex::new(()));
    let guard = gate.lock().unwrap();
    let g = Arc::clone(&gate);
    let log = Log2::default();
    let l = Arc::clone(&log);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let done_tx = Mutex::new(done_tx);
    app.preview_runner = Arc::new(move |p: &std::path::Path| {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        l.lock().unwrap().push(name.clone());
        if name == "f.txt" {
            drop(g.lock().unwrap());
        }
        let result = Preview::Text {
            lines: vec![format!("content of {name}")],
            truncated: false,
        };
        if name == "f.txt" {
            // The worker is about to send its (now stale) result.
            done_tx.lock().unwrap().send(()).unwrap();
        }
        result
    });
    cursor_to(&mut app, "f.txt");
    app.tick(); // slow request for f.txt is now blocked
    cursor_to(&mut app, "bdir");
    app.tick();
    drop(guard); // the stale f.txt result lands now
    done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("f.txt worker finished and sent its result");
    // bdir's worker can only start once the stale f.txt result has been
    // received (and dropped): wait for that.
    let start = Instant::now();
    while !log.lock().unwrap().contains(&"bdir".to_string()) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "bdir never ran");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        // bdir's own result may already be here
        !format!("{:?}", app.preview.shown).contains("content of f.txt"),
        "stale f.txt result must not be shown: {:?}",
        app.preview.shown
    );
    settle_preview(&mut app);
    assert!(
        matches!(app.preview_shown(), Some(Preview::Text { lines, .. }) if lines[0] == "content of bdir"),
        "{:?}",
        app.preview_shown()
    );
}

#[test]
fn rapid_cursor_moves_cap_the_reads_in_flight_and_the_latest_waits() {
    let (_t, mut app) = dev_app();
    let gate = Arc::new(Mutex::new(()));
    let guard = gate.lock().unwrap();
    let g = Arc::clone(&gate);
    let log = Log2::default();
    let l = Arc::clone(&log);
    app.preview_runner = Arc::new(move |p: &std::path::Path| {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        l.lock().unwrap().push(name.clone());
        drop(g.lock().unwrap());
        Preview::Text {
            lines: vec![format!("content of {name}")],
            truncated: false,
        }
    });
    let names = ["adir", "bdir", "f.txt"];
    for i in 0..10 {
        cursor_to(&mut app, names[i % 3]); // last move: names[0] = adir
        app.tick();
    }
    std::thread::sleep(Duration::from_millis(60));
    app.tick();
    assert!(
        log.lock().unwrap().len() <= preview_sched::MAX_WORKERS,
        "reads in flight are capped: {:?}",
        log.lock().unwrap()
    );
    drop(guard);
    settle_preview(&mut app);
    assert!(
        log.lock().unwrap().len() <= preview_sched::MAX_WORKERS + 1,
        "the capped ones + the latest pending only: {:?}",
        log.lock().unwrap()
    );
    assert_eq!(log.lock().unwrap().last().unwrap(), "adir");
    assert!(
        matches!(app.preview_shown(), Some(Preview::Text { lines, .. }) if lines[0] == "content of adir"),
        "{:?}",
        app.preview_shown()
    );
}

#[test]
fn old_result_is_not_shown_for_a_different_entry() {
    let (_t, mut app) = dev_app();
    counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    settle_preview(&mut app);
    assert!(app.preview_shown().is_some());
    cursor_to(&mut app, "adir");
    app.tick();
    assert!(app.preview_shown().is_none(), "no stale content for adir");
    let rows = draw_app(&mut app, 100, 30);
    assert!(!rows.join("").contains("content of f.txt"));
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows.join("").contains("content of adir"));
    assert!(!rows.join("").contains("content of f.txt"));
}

#[test]
fn dir_entry_shows_a_summary_including_unreadable_count() {
    let (_t, mut app) = dev_app();
    cursor_to(&mut app, "adir");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 30);
    assert!(
        rows.iter().any(|r| r.contains("폴더 0개, 파일 1개")),
        "{rows:?}"
    );
    app.preview_runner = Arc::new(|_| Preview::Dir {
        files: 1,
        dirs: 1,
        total_size: 0,
        truncated: false,
        errors: 3,
    });
    cursor_to(&mut app, "bdir");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows.iter().any(|r| r.contains("읽지 못함 3개")), "{rows:?}");
}

#[test]
fn parent_entry_has_nothing_to_preview() {
    let (_t, mut app) = dev_app();
    let log = counting_runner(&mut app);
    for _ in 0..3 {
        app.tick();
    }
    assert!(log.lock().unwrap().is_empty(), "cursor starts on '..'");
    assert!(!app.preview_pending());
    assert!(app.preview_shown().is_none());
}

#[test]
fn opening_the_trash_view_clears_the_preview_and_computes_no_more() {
    let (_t, mut app, _fake) = fixture_trash();
    app.set_mode(Mode::Dev);
    app.preview_debounce = Duration::ZERO;
    let log = counting_runner(&mut app);
    cursor_to(&mut app, "f.txt");
    settle_preview(&mut app);
    assert_eq!(*log.lock().unwrap(), ["f.txt"]);
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows.join("").contains("content of f.txt"), "{rows:?}");

    alt_f8(&mut app);
    assert!(app.trash_views[0].is_some(), "trash view really opened");
    wait_idle(&mut app);
    for _ in 0..5 {
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.trash_views[0].is_some());
    assert!(!app.preview_pending());
    assert!(app.preview_shown().is_none());
    assert!(app.preview.shown.is_none(), "cleared, not just hidden");
    let rows = draw_app(&mut app, 100, 30);
    assert!(!rows.join("").contains("content of f.txt"), "{rows:?}");
    assert_eq!(*log.lock().unwrap(), ["f.txt"], "no new runner call");
}

#[test]
fn preview_refreshes_after_the_panel_reloads() {
    let (t, mut app) = dev_app();
    fs::write(t.path().join("f.txt"), "version1").unwrap();
    cursor_to(&mut app, "f.txt");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 30);
    assert!(rows.join("").contains("version1"));
    fs::write(t.path().join("f.txt"), "version2").unwrap();
    app.reload_panel(0, Some(OsString::from("f.txt")));
    settle(&mut app);
    settle_preview(&mut app);
    let start = Instant::now();
    loop {
        let rows = draw_app(&mut app, 100, 30);
        if rows.join("").contains("version2") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{rows:?}");
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}
