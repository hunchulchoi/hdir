//! HDIR-9: copy and move jobs and their questions.

use super::*;

#[test]
fn f5_copies_to_other_panel() {
    let (tmp, mut app) = fixture_job();
    select_down(&mut app);
    press(&mut app, KeyCode::F(5));
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Input { value, .. } => {
            assert_eq!(value, &app.panels[1].cwd.to_string_lossy())
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_some());
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
    assert!(tmp.path().join("src/a.txt").exists());
    assert!(app.status.as_deref().unwrap().starts_with("복사 완료"));
    settle(&mut app);
    assert!(app.panels[1].entries.iter().any(|e| e.name == "a.txt"));
}

#[test]
fn f5_on_parent_is_noop() {
    let (_t, mut app) = fixture_job();
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::F(6));
    assert!(app.dialog.is_none());
}

#[test]
fn f6_moves_and_undo_moves_back() {
    let (tmp, mut app) = fixture_job();
    select_down(&mut app);
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!tmp.path().join("src/a.txt").exists());
    assert!(tmp.path().join("dst/a.txt").exists());
    assert!(app.status.as_deref().unwrap().starts_with("이동 완료"));
    assert_eq!(app.undo.len(), 1);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(tmp.path().join("src/a.txt").exists());
    assert!(!tmp.path().join("dst/a.txt").exists());
}

#[test]
fn copy_selection_clears_selection() {
    let (_t, mut app) = fixture_job();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.active_panel().selected.len(), 2);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(app.panels[0].selected.is_empty());
    assert!(app.status.as_deref().unwrap().contains("2개"));
}

#[test]
fn partial_copy_keeps_skipped_source_selected() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
    app.panels[1].reload();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.active_panel().selected.len(), 2);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app); // b.txt conflicts
    press(&mut app, KeyCode::Char('s'));
    wait_job(&mut app);
    let sel = &app.panels[0].selected;
    assert!(!sel.contains(OsStr::new("a.txt")));
    assert!(sel.contains(OsStr::new("b.txt")), "{sel:?}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn conflict_dialog_skip_keeps_dest() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice {
            title,
            message,
            options,
            ..
        } => {
            assert_eq!(title, "덮어쓰기 확인");
            // the question names the job it comes from
            assert_eq!(message.len(), 3, "{message:?}");
            assert_eq!(message[0], "이미 존재: a.txt");
            assert!(
                message[1].starts_with("작업 #1: 복사 a.txt → "),
                "{message:?}"
            );
            assert_eq!(options.len(), 5);
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Char('s'));
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn conflict_dialog_overwrite_replaces() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    press(&mut app, KeyCode::Char('o'));
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
}

#[test]
fn overwrite_all_asks_only_once() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
    app.panels[1].reload();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    for _ in 0..4 {
        press(&mut app, KeyCode::Right); // Skip -> ... -> Overwrite all
    }
    press(&mut app, KeyCode::Enter);
    let mut dialogs = 0;
    let start = std::time::Instant::now();
    while app.job.is_some() {
        app.tick();
        if app.dialog.is_some() {
            dialogs += 1;
            press(&mut app, KeyCode::Esc);
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(30));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(dialogs, 0);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "B"
    );
}

#[test]
fn the_cancel_button_of_the_conflict_dialog_cancels_and_esc_does_not() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.dialog.is_none() && app.pending_conflict.is_some());
    assert!(app.job.as_ref().is_some_and(|j| !j.cancelling));
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
    assert_eq!(app.status.as_deref(), Some("취소됨 (처리 0개)"));
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn invalid_dest_sets_error_and_no_job() {
    let (tmp, mut app) = fixture_job();
    select_down(&mut app);
    press(&mut app, KeyCode::F(5));
    for _ in 0..500 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "nope");
    press(&mut app, KeyCode::Enter);
    // Validated on the worker, not the UI thread.
    assert!(app.job.is_some());
    wait_job(&mut app);
    assert!(app.status.as_deref().unwrap().contains("대상 폴더 없음"));
    assert!(app.status.as_deref().unwrap().starts_with("오류:"));
    assert!(!tmp.path().join("src/nope").exists());
    assert!(!tmp.path().join("dst/a.txt").exists());
}

#[test]
fn relative_dest_resolves_against_active_cwd() {
    let (tmp, mut app) = fixture_job();
    fs::create_dir(tmp.path().join("src/sub")).unwrap();
    app.panels[0].reload();
    press(&mut app, KeyCode::End); // b.txt is last? sub sorts first
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt (dirs first: sub, a.txt)
    assert_eq!(name_at(&app, 0), "a.txt");
    press(&mut app, KeyCode::F(5));
    for _ in 0..500 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "sub");
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(tmp.path().join("src/sub/a.txt").exists());
}

#[test]
fn second_f5_while_running_opens_the_prompt_and_queues() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    app.question_back_to_waiting(); // job stays blocked on the conflict
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_some(), "no longer refused: it asks where to");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(6));
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.queue.waiting(), 0, "nothing was confirmed");
    // the job waits for an answer: Esc leaves it, its Cancel button stops it
    press(&mut app, KeyCode::Esc);
    assert!(app.job.as_ref().is_some_and(|j| !j.cancelling));
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
    assert_eq!(app.status.as_deref(), Some("취소됨 (처리 0개)"));
}

#[test]
fn panel_keys_work_while_job_runs() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    app.dialog = None;
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].cursor, 2);
    stop_job(&mut app);
    wait_job(&mut app);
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

// ---- review fixes (phase A) ----

#[test]
fn conflict_dialog_defaults_to_skip() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { selected, .. } => assert_eq!(*selected, 0),
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Enter); // bare Enter must be Skip
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn conflict_event_does_not_replace_open_dialog() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    select_down(&mut app);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::F(7)); // mkdir dialog while job runs
    let start = Instant::now();
    while app.pending_conflict.is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "conflict event never arrived"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(matches!(
        app.dialog.as_ref().unwrap().0,
        Dialog::Input { .. }
    ));
    press(&mut app, KeyCode::Esc);
    // no key was pressed for the job since it was confirmed: the question
    // does not jump out over the panel, it waits for Alt+J
    assert!(app.dialog.is_none());
    press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    match &app.dialog.as_ref().expect("conflict dialog queued").0 {
        Dialog::Choice { selected, .. } => assert_eq!(*selected, 0),
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
}

#[cfg(unix)]
#[test]
fn dest_with_surrounding_spaces_is_not_trimmed() {
    let (tmp, mut app) = fixture_job();
    let odd = tmp.path().join(" sp ");
    fs::create_dir(&odd).unwrap();
    select_down(&mut app);
    press(&mut app, KeyCode::F(5));
    for _ in 0..500 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, &odd.to_string_lossy());
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_some(), "status: {:?}", app.status);
    wait_job(&mut app);
    assert!(odd.join("a.txt").exists());
}

#[test]
fn cancelled_move_keeps_partial_moves_undoable() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
    app.panels[1].reload();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app); // a.txt moved, b.txt conflicts
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
    assert!(tmp.path().join("dst/a.txt").exists());
    assert_eq!(app.undo.len(), 1);
    assert_eq!(app.status.as_deref(), Some("취소됨 (처리 1개)"));
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert!(tmp.path().join("src/a.txt").exists());
}

#[test]
fn job_summary_reports_partial_moves() {
    let mut r = OpReport::failed("");
    r.outcome = OpOutcome::Done;
    r.partial = 1;
    let s = job_summary(JobKind::Move, &r);
    assert!(s.contains("일부만 이동 1개"), "{s}");
    r.partial = 0;
    assert!(!job_summary(JobKind::Move, &r).contains("일부만"));
}
