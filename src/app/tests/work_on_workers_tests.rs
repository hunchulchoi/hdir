//! Trash and undo run on a worker; what happens meanwhile.

use super::*;

// ---- round 3 part B: worker trash / undo, source panel, warnings ----

/// Blocks until `released` is set (a safety timeout so a regression fails
/// instead of hanging).
fn block_until(released: &std::sync::atomic::AtomicBool) {
    let start = Instant::now();
    while !released.load(std::sync::atomic::Ordering::SeqCst) {
        if start.elapsed() > Duration::from_secs(60) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn f8_trash_runs_on_worker_and_ui_stays_responsive() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    for n in ["f.txt", "g.txt"] {
        fs::write(tmp.path().join(n), "x").unwrap();
    }
    let released = Arc::new(AtomicBool::new(false));
    let store = Arc::new(FakeTrash::new());
    *store.gate.lock().unwrap() = Some(Arc::clone(&released));
    let mut app = App::with_trash(
        tmp.path().to_path_buf(),
        tmp.path().to_path_buf(),
        store.clone(),
    );
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' ')); // f.txt selected, cursor g.txt
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(app.status.as_deref(), Some("휴지통으로 이동 중…"));
    // UI keys still work while the worker is blocked.
    press(&mut app, KeyCode::Up);
    assert_eq!(app.panels[0].cursor, 1);
    assert_eq!(app.status.as_deref(), Some("휴지통으로 이동 중…"));
    // a copy prompt opens (it would wait in the line), Esc drops it
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    // a second delete (of g.txt only) is confirmed and waits behind the first
    // (f.txt left the selection when its delete was confirmed)
    assert!(app.panels[0].selected.is_empty());
    press(&mut app, KeyCode::Down); // cursor g.txt
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .starts_with("대기열에 넣음: 삭제"),
        "{:?}",
        app.status
    );
    assert_eq!(app.queue.waiting(), 1);
    assert!(store.trashed.lock().unwrap().is_empty());
    released.store(true, Ordering::SeqCst);
    wait_idle(&mut app);
    assert_eq!(app.status.as_deref(), Some("휴지통: 1개"));
    assert_eq!(store.trashed.lock().unwrap().len(), 2);
    assert!(app.panels[0].selected.is_empty());
    assert_eq!(app.undo.len(), 2, "one undo entry per finished job");
}

#[test]
fn task_finish_does_not_clobber_in_flight_navigation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("adir")).unwrap();
    fs::write(tmp.path().join("f.txt"), "x").unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let trash = Arc::new(FakeTrash::new());
    *trash.gate.lock().unwrap() = Some(Arc::clone(&released));
    let root = tmp.path().to_path_buf();
    let mut app = App::with_trash(root.clone(), root.clone(), trash);
    // Entries: .., adir, f.txt. Trash f.txt in the background.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some());
    // Meanwhile start a slow Enter on adir.
    let gate = gate_loader(&mut app);
    let guard = gate.lock().unwrap();
    press(&mut app, KeyCode::Up); // adir
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.panels[0].loading.as_ref().map(|r| r.kind),
        Some(LoadKind::Enter)
    );
    released.store(true, Ordering::SeqCst);
    let start = Instant::now();
    while app.task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "task stuck");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        app.panels[0].loading.as_ref().map(|r| r.kind),
        Some(LoadKind::Enter),
        "task finish replaced the pending navigation"
    );
    drop(guard);
    settle(&mut app);
    assert_eq!(
        app.panels[0].cwd.canonicalize().unwrap(),
        root.join("adir").canonicalize().unwrap()
    );
}

#[test]
fn task_finish_during_navigation_reloads_after_the_load() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("adir")).unwrap();
    fs::write(tmp.path().join("f.txt"), "x").unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let trash = Arc::new(FakeTrash::new());
    *trash.gate.lock().unwrap() = Some(Arc::clone(&released));
    let root = tmp.path().to_path_buf();
    let mut app = App::with_trash(root.clone(), root.clone(), trash);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_some());
    // Loader that lists first, then blocks: the listing predates the task's end.
    let listed = Arc::new(AtomicBool::new(false));
    let gate = Arc::new(Mutex::new(()));
    let (l, g) = (Arc::clone(&listed), Arc::clone(&gate));
    app.loader = crate::loader::Loader::with_reader(Arc::new(move |dir, hidden| {
        let res = crate::panel::read_listing(dir, hidden);
        l.store(true, Ordering::SeqCst);
        drop(g.lock().unwrap());
        res
    }));
    let guard = gate.lock().unwrap();
    press(&mut app, KeyCode::Up); // adir
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while !listed.load(Ordering::SeqCst) {
        assert!(start.elapsed() < Duration::from_secs(30), "reader stuck");
        std::thread::sleep(Duration::from_millis(2));
    }
    released.store(true, Ordering::SeqCst);
    while app.task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "task stuck");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    // The task's side effect lands after the navigation listing was read.
    fs::write(root.join("adir/new.txt"), "n").unwrap();
    drop(guard);
    settle(&mut app);
    assert_eq!(
        app.panels[0].cwd.canonicalize().unwrap(),
        root.join("adir").canonicalize().unwrap()
    );
    assert!(
        app.panels[0].entries.iter().any(|e| e.os_name == "new.txt"),
        "post-task change missing after navigation"
    );
}

#[test]
fn f8_total_failure_is_reported_without_undo_entry() {
    let failing = Arc::new(FakeTrash::new());
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("f.txt"), "x").unwrap();
    let mut app = App::with_trash(
        tmp.path().to_path_buf(),
        tmp.path().to_path_buf(),
        failing.clone(),
    );
    let key = app.panels[0].cwd.join("f.txt");
    failing
        .fail_paths
        .lock()
        .unwrap()
        .insert(key, "boom".into());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(app.status.as_deref(), Some("오류: boom"));
    assert_eq!(app.undo.len(), 0);
}

#[test]
fn f8_partial_failure_reports_counts_and_keeps_successes_undoable() {
    let (tmp, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    let _ = &tmp;
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(root.join("g.txt"), "denied".into());
    press(&mut app, KeyCode::Down); // adir
    press(&mut app, KeyCode::Down); // f.txt
    press(&mut app, KeyCode::Char(' ')); // select f.txt, cursor g.txt
    press(&mut app, KeyCode::Char(' ')); // select g.txt
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(app.status.as_deref(), Some("휴지통: 1개, 실패 1개: denied"));
    assert!(!root.join("f.txt").exists() && root.join("g.txt").exists());
    assert_eq!(app.undo.len(), 1);
    assert!(
        !app.panels[0].selected.contains(OsStr::new("f.txt")),
        "trashed one deselected"
    );
    assert!(app.panels[0].selected.contains(OsStr::new("g.txt")));
}

fn gated_undo_runner(released: Arc<std::sync::atomic::AtomicBool>) -> UndoRunner {
    Arc::new(move |op| {
        block_until(&released);
        UndoStack::apply(op)
    })
}

#[test]
fn ctrl_z_runs_on_worker_second_ctrl_z_reports_busy() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (tmp, mut app, _f) = fixture_trash();
    let dir = tmp.path().join("made");
    fs::create_dir(&dir).unwrap();
    app.undo.push(UndoOp::Mkdir { path: dir.clone() });
    let released = Arc::new(AtomicBool::new(false));
    app.undo_runner = gated_undo_runner(Arc::clone(&released));
    ctrl_z(&mut app);
    assert_eq!(app.status.as_deref(), Some("되돌리는 중…"));
    assert!(dir.exists(), "not reversed yet");
    assert_eq!(app.undo.len(), 0);
    press(&mut app, KeyCode::Down); // UI still responsive
    assert_eq!(app.panels[0].cursor, 1);
    ctrl_z(&mut app);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    released.store(true, Ordering::SeqCst);
    wait_idle(&mut app);
    settle(&mut app);
    assert_eq!(app.status.as_deref(), Some("되돌림: 폴더 생성 취소 made"));
    assert!(!dir.exists());
}

/// The older entries learn on the worker what the undo made anew, and are
/// there again below what was pushed meanwhile.
#[test]
fn an_undo_gives_the_older_entries_back() {
    for dies in [false, true] {
        let (tmp, mut app, _f) = fixture_trash();
        let at = |n: &str| tmp.path().join(n);
        fs::write(at("new"), "1").unwrap();
        let mut marks = crate::mark::Marks::default();
        marks.note(&at("new"));
        app.undo.push(UndoOp::Rename {
            from: at("old"),
            to: at("new"),
            marks,
        });
        app.undo.push(UndoOp::Mkdir { path: at("made") });
        let anew = vec![at("new")];
        app.undo_runner = Arc::new(move |_| {
            assert!(!dies, "the worker dies");
            // made again: to the entry another file, if it is not told
            fs::remove_file(&anew[0]).unwrap();
            fs::write(&anew[0], "a copy").unwrap();
            crate::undo::UndoApplied {
                message: Ok("ok".into()),
                retry: None,
                stranded: Vec::new(),
                moved: Vec::new(),
                back: Vec::new(),
                anew: anew.clone(),
            }
        });
        ctrl_z(&mut app);
        app.undo.push(UndoOp::Mkdir { path: at("later") });
        wait_idle(&mut app);
        assert_eq!(app.undo.len(), 2, "{dies}");
        assert!(matches!(app.undo.pop(), Some(UndoOp::Mkdir { .. })));
        app.undo.undo().unwrap();
        assert!(at("old").exists());
    }
}

#[test]
fn failed_undo_pushes_retry_back_after_completion() {
    let (tmp, mut app, _f) = fixture_trash();
    let (o, n) = (tmp.path().join("o"), tmp.path().join("n"));
    fs::write(&n, "2").unwrap();
    fs::write(&o, "blocker").unwrap();
    app.undo.push(UndoOp::Move {
        pairs: vec![(o, n)],
        removed_dirs: vec![],
        marks: Default::default(),
    });
    ctrl_z(&mut app);
    assert_eq!(app.undo.len(), 0);
    wait_idle(&mut app);
    assert_eq!(app.undo.len(), 1, "failed part kept for retry");
    assert!(app.status.as_deref().unwrap().contains("일부 실패"));
}

#[test]
fn finished_job_clears_selection_of_its_source_panel_only() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' ')); // left: a.txt selected
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down); // a.txt
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app); // blocked on conflict
    app.dialog = None;
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down); // right: a.txt
    press(&mut app, KeyCode::Char(' '));
    assert!(app.panels[1].selected.contains(OsStr::new("a.txt")));
    app.job
        .as_ref()
        .unwrap()
        .handle
        .answer(ConflictAnswer::OverwriteAll);
    wait_job(&mut app);
    assert!(app.panels[0].selected.is_empty(), "source panel cleared");
    assert!(
        app.panels[1].selected.contains(OsStr::new("a.txt")),
        "other panel's selection kept"
    );
}

#[test]
fn job_summary_reports_warnings() {
    let mut r = OpReport::failed("");
    r.outcome = OpOutcome::Done;
    assert!(!job_summary(JobKind::Move, &r).contains("경고"));
    r.warnings = vec!["x: 빈 원본 폴더 삭제 실패".into(), "y".into()];
    let s = job_summary(JobKind::Move, &r);
    assert!(s.contains("경고 2개"), "{s}");
    assert!(s.contains("x: 빈 원본 폴더 삭제 실패"), "{s}");
}
