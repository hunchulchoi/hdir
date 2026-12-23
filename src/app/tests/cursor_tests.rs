//! Where the cursor goes after something is deleted: through the keys, the
//! trash fake and the real job runner, in temporary folders only.

use super::*;
use std::time::{Duration, Instant};

/// Until nothing runs and both panels show what is there now.
fn settle_all(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if app.job.is_none() && app.task.is_none() && app.panels.iter().all(|p| p.loading.is_none())
        {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn name_at(app: &App, idx: usize) -> String {
    app.panels[idx].current().unwrap().name.clone()
}

/// Both panels on a folder with `d/sub/`, and f01..f40 in the left one.
fn forty() -> (TempDir, App, Fake, PathBuf) {
    let (t, mut app, fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    fs::remove_dir(root.join("adir")).unwrap();
    fs::remove_file(root.join("f.txt")).unwrap();
    fs::remove_file(root.join("g.txt")).unwrap();
    for i in 1..41 {
        fs::write(root.join(format!("f{i:02}")), "").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    (t, app, fake, root)
}

#[test]
fn f8_on_a_block_around_the_cursor_leaves_it_on_the_next_file() {
    let (_t, mut app, fake, _root) = forty();
    for i in 15..20 {
        app.panels[0].selected.insert(format!("f{i}").into());
    }
    app.panels[0].cursor = 18;
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    assert_eq!(fake.count(), 5);
    assert_eq!(name_at(&app, 0), "f20");
    assert_eq!(app.panels[0].entries.len(), 36);
}

/// Panel 1 goes into `d/sub`, panel 0 stays on `d`'s folder, cursor on `d`.
fn other_panel_inside() -> (TempDir, App, PathBuf) {
    let (t, mut app, _fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    fs::create_dir_all(root.join("d/sub dir")).unwrap();
    app.panels[0].reload();
    app.panels[1] = Panel::new(root.join("d/sub dir"));
    let at = app.panels[0].entries.iter().position(|e| e.name == "d");
    app.panels[0].cursor = at.unwrap();
    (t, app, root)
}

#[test]
fn a_panel_inside_a_trashed_folder_shows_the_folder_above_it() {
    let (_t, mut app, root) = other_panel_inside();
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    assert_eq!(app.panels[1].cwd, root);
    assert!(app.panels[1].error.is_none());
    assert_ne!(name_at(&app, 1), "..");
    assert_eq!(name_at(&app, 0), "f.txt", "the next one below `d`");
}

#[test]
fn a_panel_inside_a_moved_folder_shows_the_folder_above_it() {
    let (t, mut app, root) = other_panel_inside();
    let away = t.path().join("adir");
    press(&mut app, KeyCode::F(6));
    type_over(&mut app, away.to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    assert!(away.join("d").exists());
    assert_eq!(app.panels[1].cwd, root);
}

#[test]
fn a_panel_inside_a_permanently_deleted_folder_shows_the_folder_above_it() {
    let (_t, mut app, root) = other_panel_inside();
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::Char('y'));
    let start = Instant::now();
    while !app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "no records");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    perm_delete::later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "{:?}", app.status);
    settle_all(&mut app);
    assert!(!root.join("d").exists());
    assert_eq!(app.panels[1].cwd, root);
}

/// Replace the text of the open prompt.
fn type_over(app: &mut App, s: &str) {
    press_mods(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    for _ in 0..200 {
        press(app, KeyCode::Backspace);
    }
    type_str(app, s);
}

/// Delete `dir` behind hdir's back and read panel 1 again.
fn vanish_and_reload(app: &mut App, dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
    app.reload_after_op(1, None);
    settle_all(app);
}

#[test]
fn a_load_from_before_the_delete_does_not_use_up_the_way_out() {
    let (_t, mut app, root) = other_panel_inside();
    // on its way when the job ends, and it finds the folder still there
    app.reload_after_op(1, None);
    app.follow_removed(None, &[root.join("d")]);
    assert!(app.panels[1].loading.is_some());
    settle_all(&mut app);
    vanish_and_reload(&mut app, &root.join("d"));
    assert_eq!(app.panels[1].cwd, root);
}

#[test]
fn a_later_job_that_has_nothing_to_do_with_the_panel_keeps_the_way_out() {
    let (_t, mut app, root) = other_panel_inside();
    app.follow_removed(None, &[root.join("d")]);
    app.follow_removed(None, &[root.join("f.txt")]);
    vanish_and_reload(&mut app, &root.join("d"));
    assert_eq!(app.panels[1].cwd, root);
}

#[test]
fn a_panel_that_navigated_does_not_jump_later() {
    let (_t, mut app, root) = other_panel_inside();
    let other = root.join("d/other");
    fs::create_dir(&other).unwrap();
    // the delete failed: `d` is still there
    app.follow_removed(None, &[root.join("d")]);
    app.go_local_dir(1, other.clone());
    settle_all(&mut app);
    vanish_and_reload(&mut app, &other);
    assert_eq!(app.panels[1].cwd, other);
}

#[test]
fn a_reload_after_a_failed_delete_forgets_the_way_out() {
    let (_t, mut app, root) = other_panel_inside();
    app.follow_removed(None, &[root.join("d")]);
    app.reload_after_op(1, None);
    settle_all(&mut app);
    vanish_and_reload(&mut app, &root.join("d"));
    assert_eq!(app.panels[1].cwd, root.join("d/sub dir"));
}

/// Panel 1 inside `name`, one of the folders of `root`, which then goes.
fn left_from(dirs: &[&str], name: &str, sort: crate::panel::Sort) -> String {
    let (_t, mut app, _fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    fs::remove_dir(root.join("adir")).unwrap();
    for d in dirs {
        fs::create_dir(root.join(d)).unwrap();
    }
    app.panels[1] = Panel::new(root.join(name));
    app.panels[1].sort = sort;
    app.follow_removed(None, &[root.join(name)]);
    vanish_and_reload(&mut app, &root.join(name));
    assert_eq!(app.panels[1].cwd, root);
    name_at(&app, 1)
}

#[test]
fn the_cursor_lands_where_the_vanished_folder_was() {
    let by_name = crate::panel::Sort::default();
    assert_eq!(left_from(&["a", "d", "e"], "d", by_name), "e");
    // no folder below it: the files are next in the order shown
    assert_eq!(left_from(&["a", "d"], "d", by_name), "f.txt");
    let reversed = crate::panel::Sort {
        reverse: true,
        ..by_name
    };
    assert_eq!(left_from(&["a", "d", "e"], "d", reversed), "a");
    // by date the folder's place is not known: on `..`, so that a quick
    // second F8 does not hit an entry the user never chose
    let by_time = crate::panel::Sort {
        key: crate::panel::SortKey::Time,
        reverse: false,
    };
    assert_eq!(left_from(&["a", "d", "e"], "d", by_time), "..");
}

#[test]
fn entering_a_folder_that_a_job_took_away_meanwhile_stays_and_shows_what_is_there() {
    let (_t, mut app, root) = other_panel_inside();
    app.panels[1] = Panel::new(&root);
    fs::remove_dir_all(root.join("d")).unwrap();
    app.go_local_dir(1, root.join("d"));
    app.follow_removed(None, &[root.join("d")]);
    app.reload_after_op(1, None);
    settle_all(&mut app);
    assert_eq!(app.panels[1].cwd, root);
    assert_eq!(app.panels[1].error, None);
    assert!(app.panels[1].entries.iter().all(|e| e.name != "d"));
}

/// Ctrl+Z, with panel 1 inside `dir`, until everything has settled.
fn undo_with_panel_1_in(app: &mut App, dir: &Path) {
    app.panels[1] = Panel::new(dir);
    press_mods(app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_all(app);
}

#[test]
fn a_panel_inside_a_folder_whose_creation_was_undone_shows_the_folder_above_it() {
    let (_t, mut app, _fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "새 폴더");
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    let made = root.join("새 폴더");
    assert!(made.is_dir());
    undo_with_panel_1_in(&mut app, &made);
    assert!(!made.exists(), "{:?}", app.status);
    assert_eq!(app.panels[1].cwd, root);
    assert!(app.panels[1].error.is_none());
}

#[test]
fn a_panel_inside_a_folder_whose_move_was_undone_shows_the_folder_above_it() {
    let (_t, mut app, root) = other_panel_inside();
    // spelled as the panel spells it (GitHub's temporary folder has a short
    // `RUNNER~1` name too; that is another test)
    let away = root.join("adir");
    app.panels[1] = Panel::new(&root);
    press(&mut app, KeyCode::F(6));
    type_over(&mut app, away.to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    settle_all(&mut app);
    undo_with_panel_1_in(&mut app, &away.join("d/sub dir"));
    assert!(root.join("d/sub dir").is_dir(), "{:?}", app.status);
    assert_eq!(app.panels[1].cwd, away);
}

#[test]
fn an_undo_that_fails_leaves_the_panel_where_it_is() {
    let (_t, mut app, root) = other_panel_inside();
    // not empty, so the undo cannot remove it
    app.undo.push(UndoOp::Mkdir {
        path: root.join("d"),
    });
    undo_with_panel_1_in(&mut app, &root.join("d/sub dir"));
    assert!(root.join("d/sub dir").is_dir());
    assert_eq!(app.panels[1].cwd, root.join("d/sub dir"));
    assert!(app.panels[1].error.is_none());
}

#[test]
fn with_nothing_after_it_the_cursor_takes_the_entry_before() {
    let (_t, mut app, _fake) = fixture_trash();
    let root = app.panels[0].cwd.clone();
    for f in ["f.txt", "g.txt"] {
        fs::remove_file(root.join(f)).unwrap();
    }
    fs::create_dir(root.join("m")).unwrap();
    fs::create_dir(root.join("z")).unwrap();
    app.panels[1] = Panel::new(root.join("z"));
    app.follow_removed(None, &[root.join("z")]);
    vanish_and_reload(&mut app, &root.join("z"));
    assert_eq!(name_at(&app, 1), "m");
}

/// Enter while the reload after a job is still running takes its place.
fn enter_during_the_reload(target_gone_only: bool) -> (TempDir, App, PathBuf) {
    let (t, mut app, root) = other_panel_inside();
    let cwd = root.join("d/sub dir");
    let target = cwd.join("x");
    app.follow_removed(None, &[root.join("d")]);
    app.reload_after_op(1, None);
    if !target_gone_only {
        fs::remove_dir_all(root.join("d")).unwrap();
    }
    app.go_local_dir(1, target);
    settle_all(&mut app);
    (t, app, root)
}

#[test]
fn a_failed_enter_during_the_reload_still_leaves_the_vanished_folder() {
    let (_t, app, root) = enter_during_the_reload(false);
    assert_eq!(app.panels[1].cwd, root);
    assert_eq!(app.panels[1].error, None);
}

#[test]
fn a_failed_enter_stays_in_a_folder_that_is_still_there() {
    let (_t, app, root) = enter_during_the_reload(true);
    assert_eq!(app.panels[1].cwd, root.join("d/sub dir"));
}

#[test]
fn a_folder_that_only_cannot_be_read_is_not_left() {
    let (_t, mut app, root) = other_panel_inside();
    let blocked = app.panels[1].cwd.clone();
    app.loader = crate::loader::Loader::with_reader(std::sync::Arc::new(move |dir, hidden| {
        if dir == blocked {
            return Err("access denied".to_string());
        }
        crate::panel::read_listing(dir, hidden)
    }));
    // the delete failed, and the folder cannot be read for another reason
    app.follow_removed(None, &[root.join("d")]);
    app.reload_after_op(1, None);
    settle_all(&mut app);
    assert_eq!(app.panels[1].cwd, root.join("d/sub dir"));
    assert_eq!(app.panels[1].error.as_deref(), Some("access denied"));
}

#[test]
fn an_undo_whose_worker_died_still_lets_the_panel_leave() {
    let (_t, mut app, root) = other_panel_inside();
    app.undo_runner = std::sync::Arc::new(|op| {
        if let UndoOp::Rename { to, .. } = op {
            fs::remove_dir_all(to).unwrap();
        }
        panic!("the worker dies");
    });
    app.undo.push(UndoOp::Rename {
        from: root.join("old"),
        to: root.join("d"),
        marks: Default::default(),
    });
    undo_with_panel_1_in(&mut app, &root.join("d/sub dir"));
    assert_eq!(app.panels[1].cwd, root);
}

/// An operation may hold a path typed with an 8.3 name (`%TEMP%` often has
/// one), while the panel shows the long one.
#[cfg(windows)]
#[test]
fn an_undo_that_knows_the_folder_by_its_short_name_lets_the_panel_leave() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let (_t, mut app, _fake) = fixture_trash();
    let above = app.panels[0].cwd.join("a long folder name");
    let made = above.join("made");
    fs::create_dir_all(&made).unwrap();
    let wide: Vec<u16> = above.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = [0u16; 1024];
    // SAFETY: `wide` ends in NUL and `buf` is as long as the call is told.
    let n = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
            wide.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    };
    let short = PathBuf::from(OsString::from_wide(&buf[..n as usize]));
    if n == 0 || short.file_name() == above.file_name() {
        eprintln!("SKIPPED: this volume makes no short names");
        return;
    }
    app.undo.push(UndoOp::Mkdir {
        path: short.join("made"),
    });
    undo_with_panel_1_in(&mut app, &made);
    assert!(!made.exists(), "{:?}", app.status);
    assert_eq!(app.panels[1].cwd, above);
}

/// The owner column while a directory service does not answer: the list is
/// there without the names, and they come into it where it stands.
#[cfg(unix)]
#[test]
fn owner_names_come_into_a_list_that_stays_as_it_is() {
    let (_t, mut app, _fake, _root) = forty();
    let cfg = tempfile::tempdir().unwrap();
    let columns = "[columns]\nclassic = [\"name\", \"owner\"]\n";
    fs::write(cfg.path().join("config.toml"), columns).unwrap();
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    settle_all(&mut app);
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = std::sync::Mutex::new(hold);
    let lookup = std::sync::Arc::new(move |_| {
        let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(60));
        crate::owner::Found {
            name: "slowpoke".into(),
            sure: true,
        }
    });
    app.loader = crate::loader::Loader::default().with_owner_lookup(lookup);
    app.loader.set_want_owner(true);
    let start = Instant::now();
    app.reload_both();
    settle_all(&mut app);
    assert!(start.elapsed() < Duration::from_secs(20), "it waited");
    app.active = 0;
    for _ in 0..5 {
        app.handle_key(KeyEvent::from(KeyCode::Down));
    }
    let picked = name_at(&app, 0);
    app.panels[0].selected.insert(picked.clone().into());
    let seen = |app: &mut App| {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let cells = t.backend().buffer().content().iter();
        cells.map(|c| c.symbol()).collect::<String>()
    };
    let before = seen(&mut app);
    assert!(before.contains("f01") && !before.contains("slowpoke"));
    let order: Vec<_> = app.panels[0]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect();
    release.send(()).unwrap();
    // `tick` says that there is something to draw
    // (of the clock, too)
    while !(app.tick() && seen(&mut app).matches("slowpoke").count() > 10) {
        assert!(start.elapsed() < Duration::from_secs(50), "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
    let now: Vec<_> = app.panels[0]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect();
    assert_eq!(now, order);
    assert_eq!(name_at(&app, 0), picked);
    assert_eq!(app.panels[0].selected.len(), 1);
}
