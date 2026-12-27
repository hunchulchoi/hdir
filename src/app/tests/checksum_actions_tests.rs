use super::*;

fn wait_checksum(app: &mut App) {
    let start = std::time::Instant::now();
    while app.checksum.is_some() {
        assert!(start.elapsed().as_secs() < 30, "checksum worker timed out");
        app.tick_checksum();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// An app with the cursor of both panels on `name` (content `abc`).
fn on_file(name: &str) -> (TempDir, App) {
    let (t, mut app) = fixture();
    fs::write(t.path().join(name), b"abc").unwrap();
    point_at(&mut app, name);
    (t, app)
}

fn point_at(app: &mut App, name: &str) {
    for p in &mut app.panels {
        p.reload();
        p.cursor = p.entries.iter().position(|e| e.name == name).unwrap();
    }
}

fn title(app: &App) -> Option<&str> {
    match &app.dialog {
        Some((Dialog::Choice { title, .. }, PendingAction::Checksum { .. })) => Some(title),
        _ => None,
    }
}

#[test]
fn a_result_waits_under_any_window_and_shows_once_it_closes() {
    for open in [
        Action::Help,
        Action::CommandPalette,
        Action::Menu,
        Action::Properties,
        Action::JobList,
    ] {
        let (_t, mut app) = on_file("x.bin");
        app.panel_action(Action::Checksum);
        app.panel_action(open);
        assert!(!app.calm(), "{open:?} opened nothing");
        wait_checksum(&mut app);
        for _ in 0..3 {
            app.tick_checksum();
        }
        assert!(app.dialog.is_none(), "over {open:?}");
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("완료")),
            "{open:?}: {:?}",
            app.status
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.calm(), "{open:?} did not close");
        assert!(app.tick_checksum());
        assert!(title(&app).is_some(), "after {open:?}");
    }
}

#[test]
fn results_that_wait_are_all_shown_in_their_order() {
    let (_t, mut app) = on_file("x.bin");
    app.dialog = Some((Dialog::input("mkdir", "name", ""), PendingAction::Notice));
    app.panel_action(Action::Checksum);
    wait_checksum(&mut app);
    app.panel_action(Action::CompareChecksum);
    wait_checksum(&mut app);
    app.dialog = None;
    app.tick_checksum();
    assert_eq!(title(&app), Some("체크섬 (SHA-256 / MD5)"));
    app.tick_checksum();
    assert_eq!(title(&app), Some("체크섬 (SHA-256 / MD5)"), "one at a time");
    app.dialog = None;
    app.tick_checksum();
    assert_eq!(title(&app), Some("체크섬 비교"));
    assert_eq!(app.status.as_deref(), Some("체크섬 일치"));
    app.dialog = None;
    assert!(!app.tick_checksum());
}

#[test]
fn a_result_that_waited_leaves_a_newer_status_line_alone() {
    let (_t, mut app) = on_file("x.bin");
    app.dialog = Some((Dialog::input("mkdir", "name", ""), PendingAction::Notice));
    app.panel_action(Action::Checksum);
    wait_checksum(&mut app);
    // closing the prompt said something
    app.dialog = None;
    app.status = Some("mkdir: cancelled".into());
    assert!(app.tick_checksum());
    assert!(title(&app).is_some());
    assert_eq!(app.status.as_deref(), Some("mkdir: cancelled"));
    // its own "done, waiting" does go
    app.panel_action(Action::Checksum);
    wait_checksum(&mut app);
    assert!(app.status.as_deref().is_some_and(|s| s.contains("완료")));
    app.dialog = None;
    assert!(app.tick_checksum());
    assert_eq!(app.status, None);
}

#[test]
fn a_result_waits_for_the_leader_menu() {
    let (_t, mut app) = on_file("x.bin");
    app.panel_action(Action::Checksum);
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_some());
    wait_checksum(&mut app);
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::Esc);
    assert!(app.leader.is_none());
    assert!(app.tick_checksum());
    assert!(title(&app).is_some());
}

#[test]
fn a_worker_that_ends_without_an_answer_is_reported() {
    let (_t, mut app) = fixture();
    let (tx, rx) = mpsc::channel();
    app.checksum = Some(ChecksumJob {
        row: BesideRow::default(),
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
    });
    drop(tx);
    assert!(app.tick_checksum());
    assert!(app.checksum.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("실패")));
}

#[test]
fn esc_on_the_panel_cancels_the_running_checksum() {
    let (_t, mut app) = fixture();
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    app.checksum = Some(ChecksumJob {
        row: BesideRow::default(),
        cancel: Arc::clone(&cancel),
        rx,
    });
    press(&mut app, KeyCode::Esc);
    assert!(cancel.load(Ordering::Relaxed));
    tx.send(ChecksumResult::Single {
        source: crate::checksum::Source {
            name: "x".into(),
            folder: "/".into(),
        },
        result: Ok(None),
    })
    .unwrap();
    assert!(app.tick_checksum());
    assert!(app.dialog.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("취소됨")));
}

/// The result window of `action` as rows of text at `width` columns.
fn drawn(app: &App, width: u16) -> String {
    drawn_in(app, width, 24)
}

fn drawn_in(app: &App, width: u16, height: u16) -> String {
    let (dialog, _) = app.dialog.as_ref().expect("no window");
    let mut term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    term.draw(|f| crate::dialog::render(f, f.area(), dialog))
        .unwrap();
    let buf = term.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let s = buf[(x, y)].symbol();
            out.push_str(s);
            x += unicode_width::UnicodeWidthStr::width(s).max(1) as u16;
        }
        out.push('\n');
    }
    out
}

/// Both panels in their own deep folder, on a file there.
fn in_deep_folders() -> (TempDir, App) {
    let (t, mut app) = fixture();
    for (i, end) in ["왼쪽-it's", "right side"].iter().enumerate() {
        let dir = t
            .path()
            .join("a_rather_long_folder_name_to_be_cut_somewhere")
            .join("and_another_one_below_it_that_is_long_too")
            .join(end);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("app.log"), b"abc").unwrap();
        app.panels[i].cwd = dir;
        app.panels[i].reload();
        app.panels[i].cursor = app.panels[i]
            .entries
            .iter()
            .position(|e| e.name == "app.log")
            .unwrap();
    }
    (t, app)
}

#[test]
fn a_result_shows_the_folder_and_whole_digests_at_60_and_100_columns() {
    const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    for action in [Action::Checksum, Action::CompareChecksum] {
        let (_t, mut app) = in_deep_folders();
        app.panel_action(action);
        wait_checksum(&mut app);
        for width in [60, 100] {
            let text = drawn(&app, width);
            println!("{text}");
            assert!(text.contains("왼쪽-it's"), "{width}: {text}");
            assert!(text.contains('…'), "{width}: {text}");
            if action == Action::CompareChecksum {
                assert!(text.contains("right side"), "{width}: {text}");
            }
            let joined: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            assert!(joined.contains(SHA), "{width}: {text}");
            assert!(text.contains("[ 닫기 ]"), "{width}: {text}");
        }
        match app.dialog.take() {
            Some((_, PendingAction::Checksum { sha256, .. })) => assert_eq!(sha256, SHA),
            other => panic!("unexpected dialog: {other:?}"),
        }
    }
}

#[test]
fn the_buttons_and_the_verdict_stay_on_low_screens() {
    const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    for action in [Action::Checksum, Action::CompareChecksum] {
        let (_t, mut app) = in_deep_folders();
        app.panel_action(action);
        wait_checksum(&mut app);
        let compare = action == Action::CompareChecksum;
        for (width, height) in [(80, 24), (60, 18), (60, 14), (40, 10)] {
            let text = drawn_in(&app, width, height);
            println!("{width}x{height}\n{text}");
            let at = format!("{action:?} {width}x{height}:\n{text}");
            assert!(text.contains("[ 닫기 ]"), "{at}");
            assert!(text.contains('└'), "{at}");
            let first = if compare {
                "결과: 일치"
            } else {
                "파일: app.log"
            };
            assert!(text.contains(first), "{at}");
            let digests: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            let whole = digests.matches(SHA).count();
            let missing = text.contains("… (줄임)");
            match height {
                // the folders go first, and nothing else
                14 if compare => {
                    assert!(!text.contains("폴더:"), "{at}");
                    assert_eq!(whole, 2, "{at}");
                    assert!(!missing, "{at}");
                }
                // then whole lines, never half a digest
                10 if compare => {
                    assert!(missing, "{at}");
                    assert_eq!(whole, 1, "{at}");
                }
                10 => assert_eq!(whole, 1, "{at}"),
                _ => {
                    assert!(text.contains("폴더:"), "{at}");
                    assert_eq!(whole, if compare { 2 } else { 1 }, "{at}");
                    assert!(!missing, "{at}");
                }
            }
        }
    }
}

#[test]
fn a_failure_names_the_file_and_in_a_comparison_the_side() {
    let (t, mut app) = on_file("x.bin");
    fs::write(t.path().join("b.bin"), b"abc").unwrap();
    app.panels[1].reload();
    app.panels[1].cursor = app.panels[1]
        .entries
        .iter()
        .position(|e| e.name == "b.bin")
        .unwrap();
    fs::remove_file(t.path().join("b.bin")).unwrap();
    app.panel_action(Action::CompareChecksum);
    wait_checksum(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains("비교 실패: [R] b.bin: "), "{status}");
    fs::remove_file(t.path().join("x.bin")).unwrap();
    app.panel_action(Action::Checksum);
    wait_checksum(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains("계산 실패: x.bin: "), "{status}");
    assert!(app.dialog.is_none());
}

#[cfg(unix)]
#[test]
fn a_fifo_and_a_symlink_are_refused_without_hanging() {
    let (t, mut app) = on_file("x.bin");
    let fifo = t.path().join("pipe");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    std::os::unix::fs::symlink(t.path().join("x.bin"), t.path().join("ln")).unwrap();
    for action in [Action::Checksum, Action::CompareChecksum] {
        point_at(&mut app, "pipe");
        app.panel_action(action);
        wait_checksum(&mut app);
        assert!(app.dialog.is_none());
        assert!(app.status.as_deref().is_some_and(|s| s.contains("실패")));
        point_at(&mut app, "ln");
        app.panel_action(action);
        assert!(app.checksum.is_none());
        assert!(app.status.as_deref().is_some_and(|s| s.contains("링크")));
    }
}

#[test]
fn checksum_single_and_compare_work_and_refuse_remote() {
    let (t, mut app) = fixture();
    let a = t.path().join("a.bin");
    let b = t.path().join("b.bin");
    fs::write(&a, b"abc").unwrap();
    fs::write(&b, b"abc").unwrap();
    app.panels[0].reload();
    app.panels[1].reload();
    let ia = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "a.bin")
        .unwrap();
    let ib = app.panels[1]
        .entries
        .iter()
        .position(|e| e.name == "b.bin")
        .unwrap();
    app.panels[0].cursor = ia;
    app.panels[1].cursor = ib;

    // Single checksum
    app.panel_action(Action::Checksum);
    wait_checksum(&mut app);
    match app.dialog.take() {
        Some((Dialog::Choice { message, .. }, PendingAction::Checksum { sha256, md5 })) => {
            assert_eq!(
                sha256,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
            assert_eq!(md5, "900150983cd24fb0d6963f7d28e17f72");
            assert!(message.iter().any(|l| l.contains(&sha256)));
        }
        other => panic!("unexpected dialog: {other:?}"),
    }

    // Compare matching files
    app.panel_action(Action::CompareChecksum);
    wait_checksum(&mut app);
    assert!(app.status.as_deref().is_some_and(|s| s.contains("일치")));
    app.dialog = None;

    // Compare differing files
    fs::write(&b, b"xyz").unwrap();
    app.panel_action(Action::CompareChecksum);
    wait_checksum(&mut app);
    assert!(app.status.as_deref().is_some_and(|s| s.contains("불일치")));
    app.dialog = None;

    // Remote panel refused
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    app.panel_action(Action::Checksum);
    assert!(app.checksum.is_none());
    assert!(app.status.as_deref().is_some_and(|s| s.contains("원격")));

    // Open dialog is never clobbered by a finishing checksum
    let (t2, mut app2) = fixture();
    let f = t2.path().join("x.bin");
    fs::write(&f, b"abc").unwrap();
    app2.panels[0].reload();
    app2.panels[0].cursor = app2.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "x.bin")
        .unwrap();
    app2.dialog = Some((Dialog::input("mkdir", "name", ""), PendingAction::Notice));
    app2.panel_action(Action::Checksum);
    wait_checksum(&mut app2);
    assert!(matches!(
        app2.dialog,
        Some((Dialog::Input { .. }, PendingAction::Notice))
    ));
    assert_eq!(app2.pending_checksum.len(), 1);
    app2.dialog = None;
    assert!(app2.tick_checksum());
    assert!(matches!(
        app2.dialog,
        Some((Dialog::Choice { .. }, PendingAction::Checksum { .. }))
    ));

    // Parent (..) is refused
    app2.dialog = None;
    app2.panels[0].cursor = 0; // ".."
    app2.panel_action(Action::Checksum);
    assert!(app2.checksum.is_none());
    assert!(app2.status.as_deref().is_some_and(|s| s.contains("폴더")));

    // Esc cancels active checksum
    app2.panels[0].cursor = app2.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "x.bin")
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    app2.checksum = Some(ChecksumJob {
        row: BesideRow::default(),
        cancel: Arc::clone(&cancel),
        rx,
    });
    app2.panel_action(Action::CancelJob);
    assert!(cancel.load(Ordering::Relaxed));
    drop(tx);
    assert!(app2.tick_checksum());
    assert!(app2.checksum.is_none());
}
