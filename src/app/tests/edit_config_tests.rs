//! HDIR-457: editing config.toml from hdir.

use super::*;

const MENU: &str = "설정 파일 편집";

/// What the fake editor saw: the path, and the file's text (`None`: no file).
type Seen = Arc<Mutex<Vec<(PathBuf, Option<String>)>>>;

/// An editor that records the file it got, then writes `saves` into it.
fn editor(app: &mut App, saves: Option<&'static str>) -> Seen {
    let seen = Seen::default();
    let s = Arc::clone(&seen);
    app.editor_vars = (None, Some("ed".into()));
    app.editor_runner = Arc::new(move |argv: &[OsString]| {
        let path = PathBuf::from(argv.last().unwrap());
        s.lock()
            .unwrap()
            .push((path.clone(), fs::read_to_string(&path).ok()));
        if let Some(text) = saves {
            fs::write(&path, text).unwrap();
        }
        Ok(())
    });
    seen
}

/// The app with a config folder that is not there yet.
fn no_config() -> (TempDir, TempDir, App, PathBuf) {
    let (t, mut app) = fixture();
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("새 설정 'a' b").join("hdir");
    app.configure(Some(dir.clone()), Some("truecolor"));
    let file = dir.join("config.toml");
    (t, base, app, file)
}

fn choose(app: &mut App) {
    press(app, KeyCode::F(9));
    pick(app, MENU);
}

fn run(app: &mut App) {
    app.run_edit(|f| Ok(f()));
    settle_task(app);
    app.tick();
    settle_task(app);
    settle(app);
}

#[test]
fn cfgedit_the_menu_the_palette_and_the_leader_offer_it() {
    let (_t, cfg, mut app) = app_with_dir("");
    editor(&mut app, None);
    let file = cfg.path().join("config.toml");
    let argv = |app: &App| app.pending_edit.as_ref().map(|j| j.argv.clone());
    let want = Some(vec![OsString::from("ed"), file.into_os_string()]);

    press(&mut app, KeyCode::F(9));
    let items = menu_items(&app);
    let reload = items.iter().position(|i| i == "설정 다시 읽기").unwrap();
    assert_eq!(items[reload + 1], MENU);
    pick(&mut app, MENU);
    assert_eq!(argv(&app), want, "menu");

    app.pending_edit = None;
    press_mods(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    type_str(&mut app, "edit_config");
    app.palette_settle = Duration::ZERO;
    press(&mut app, KeyCode::Enter);
    assert_eq!(argv(&app), want, "palette");

    app.pending_edit = None;
    for c in ['\\', 'z', 'e'] {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(argv(&app), want, "leader");
}

#[test]
fn cfgedit_a_missing_file_is_made_just_before_the_editor_and_told() {
    let (_t, _b, mut app, file) = no_config();
    let seen = editor(&mut app, None);
    choose(&mut app);
    assert!(app.has_pending_edit(), "{:?}", app.status);
    assert!(!file.exists(), "not made before the editor is to start");
    run(&mut app);
    let got = seen.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, file);
    assert_eq!(got[0].1.as_deref(), Some(config::starter_text().as_str()));
    let status = app.status.clone().unwrap();
    let made = format!("설정 파일을 새로 만들었습니다: {}", file.display());
    assert!(status.starts_with(&made), "{status}");
    assert!(status.contains("설정을 다시 읽었음"), "{status}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn cfgedit_an_existing_file_is_left_as_it_is() {
    let text = "# 내 설정\n[theme]\nclassic = \"dark\"\n";
    let (_t, cfg, mut app) = app_with_dir(text);
    let seen = editor(&mut app, None);
    choose(&mut app);
    run(&mut app);
    assert_eq!(seen.lock().unwrap()[0].1.as_deref(), Some(text));
    let file = cfg.path().join("config.toml");
    assert_eq!(fs::read_to_string(file).unwrap(), text);
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

#[cfg(unix)]
#[test]
fn cfgedit_a_symlink_at_the_path_is_never_replaced_or_written() {
    for target_exists in [true, false] {
        let (_t, cfg, mut app) = app_with_dir("");
        let file = cfg.path().join("config.toml");
        let target = cfg.path().join("dotfiles.toml");
        fs::remove_file(&file).unwrap();
        if target_exists {
            fs::write(&target, "# mine\n").unwrap();
        }
        std::os::unix::fs::symlink(&target, &file).unwrap();
        let seen = editor(&mut app, None);
        choose(&mut app);
        run(&mut app);
        assert_eq!(seen.lock().unwrap()[0].0, file);
        assert!(file.is_symlink());
        assert_eq!(
            fs::read_to_string(&target).ok().as_deref(),
            target_exists.then_some("# mine\n")
        );
        let status = app.status.clone().unwrap_or_default();
        assert!(!status.contains("새로 만들었습니다"), "{status}");
    }
}

#[test]
fn cfgedit_what_the_editor_saved_takes_effect() {
    let (_t, _c, mut app) = app_with_dir("");
    editor(
        &mut app,
        Some("[theme]\nclassic = \"dark\"\n[keys.bind]\ncopy = [\"Ctrl+J\"]\n"),
    );
    choose(&mut app);
    run(&mut app);
    assert_eq!(app.theme.name, "dark");
    let keys = app.settings.keymap.keys_for(Context::Panel, Action::Copy);
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].to_string(), "Ctrl+J");
}

#[test]
fn cfgedit_a_broken_save_keeps_the_settings_and_names_the_line() {
    let (_t, _c, mut app) = app_with_dir("[theme]\nclassic = \"dark\"\n");
    editor(&mut app, Some("[theme]\nclassic = \n"));
    choose(&mut app);
    run(&mut app);
    assert_eq!(app.theme.name, "dark");
    let status = app.status.clone().unwrap();
    assert!(status.contains("해석 실패"), "{status}");
    assert!(
        app.settings.warnings[0].contains("line 2"),
        "{:?}",
        app.settings.warnings
    );
}

#[test]
fn cfgedit_an_error_in_a_new_file_is_told_before_the_path() {
    let (_t, _b, mut app, file) = no_config();
    editor(&mut app, Some("[theme]\nclassic = \n"));
    choose(&mut app);
    run(&mut app);
    assert!(file.exists());
    let status = app.status.clone().unwrap();
    let error = status.find("해석 실패").expect(&status);
    assert!(
        error < status.find("새로 만들었습니다").expect(&status),
        "{status}"
    );
    let drawn = draw_app(&mut app, 80, 24).join("\n");
    assert!(drawn.contains("해석 실패"), "{drawn}");
}

#[test]
fn cfgedit_the_vim_preset_has_it_in_its_view_group() {
    let (_t, cfg, mut app) = app_with_dir("[keys]\npreset = \"vim\"\n");
    editor(&mut app, None);
    for c in ['\\', 'z', 'e'] {
        press(&mut app, KeyCode::Char(c));
    }
    let file = cfg.path().join("config.toml").into_os_string();
    let argv = app.pending_edit.as_ref().map(|j| j.argv.clone());
    assert_eq!(
        argv,
        Some(vec![OsString::from("ed"), file]),
        "{:?}",
        app.status
    );
}

#[test]
fn cfgedit_an_unknown_config_folder_says_so_and_runs_nothing() {
    let (_t, mut app) = fixture();
    let seen = editor(&mut app, None);
    choose(&mut app);
    assert!(!app.has_pending_edit());
    assert!(app.task.is_none());
    assert!(seen.lock().unwrap().is_empty());
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("설정 폴더를 알 수 없음"), "{status}");
}

#[test]
fn cfgedit_a_remote_panel_still_edits_the_file_here() {
    let (_t, cfg, mut app) = app_with_dir("");
    let seen = editor(&mut app, Some("[theme]\nclassic = \"dark\"\n"));
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    // the same path text as the config folder: not an entry of this panel
    app.panels[0].cwd = cfg.path().to_path_buf();
    choose(&mut app);
    assert!(app.task.is_none(), "nothing is fetched");
    assert!(app.waiting_edit.is_none());
    let job = app.pending_edit.as_ref().expect("an edit is queued");
    assert_eq!(job.argv[1], cfg.path().join("config.toml").into_os_string());
    assert!(!job.listed);
    run(&mut app);
    let file = cfg.path().join("config.toml");
    assert_eq!(seen.lock().unwrap()[0].0, file);
    assert_eq!(app.theme.name, "dark");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
    assert!(app.panels[0].location.is_remote());
}

#[test]
fn cfgedit_inside_an_archive_it_still_edits_the_file_here() {
    let (t, cfg, mut app) = app_with_dir("");
    let seen = editor(&mut app, Some("[theme]\nclassic = \"dark\"\n"));
    super::archive_app::make_zip(&t.path().join("z.zip"));
    app.reload_both();
    settle(&mut app);
    cursor_to(&mut app, "z.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    choose(&mut app);
    let job = app.pending_edit.as_ref().expect("an edit is queued");
    assert_eq!(job.argv[1], cfg.path().join("config.toml").into_os_string());
    run(&mut app);
    assert_eq!(seen.lock().unwrap()[0].0, cfg.path().join("config.toml"));
    assert_eq!(app.theme.name, "dark");
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
    assert!(app.panels[0].location.is_archive());
    assert!(app.panels[0].current().is_some(), "still lists the archive");
}

#[test]
fn cfgedit_an_editor_that_does_not_start_leaves_no_new_file() {
    let (_t, _b, mut app, file) = no_config();
    app.editor_vars = (None, Some("ed".into()));
    app.editor_runner =
        Arc::new(|argv: &[OsString]| crate::editor::told(argv, Err("no such program".into())));
    choose(&mut app);
    run(&mut app);
    assert!(!file.exists());
    let status = app.status.clone().unwrap();
    assert!(status.contains("편집기 실행 실패"), "{status}");
}

#[test]
fn cfgedit_a_file_that_cannot_be_made_is_told_and_no_editor_runs() {
    let (_t, mut app) = fixture();
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("hdir");
    app.configure(Some(dir.clone()), Some("truecolor"));
    let seen = editor(&mut app, None);
    // a file where the folder is to be
    fs::write(&dir, "").unwrap();
    choose(&mut app);
    run(&mut app);
    assert!(seen.lock().unwrap().is_empty());
    let status = app.status.clone().unwrap();
    assert!(!status.contains("설정을 다시 읽었음"), "{status}");
    assert!(app.task.is_none());
}

#[test]
fn cfgedit_an_editor_error_stays_beside_the_reload() {
    let (_t, _c, mut app) = app_with_dir("");
    app.editor_vars = (None, Some("ed".into()));
    app.editor_runner = Arc::new(|argv: &[OsString]| crate::editor::told(argv, Ok(Some(3))));
    choose(&mut app);
    run(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains("종료 코드 3"), "{status}");
    assert!(status.contains("설정을 다시 읽었음"), "{status}");
}

#[test]
fn cfgedit_the_reload_waits_for_a_task_that_runs() {
    let (_t, _c, mut app) = app_with_dir("");
    editor(&mut app, Some("[theme]\nclassic = \"dark\"\n"));
    choose(&mut app);
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    app.run_edit(|f| Ok(f()));
    assert_ne!(app.theme.name, "dark");
    drop(tx);
    app.tick();
    app.tick();
    settle_task(&mut app);
    assert_eq!(app.theme.name, "dark");
}

const MADE: &str = "새로 만들었습니다";

/// M1: whether to make the file is decided once, at the choice.
#[test]
fn cfgedit_a_file_there_at_the_choice_is_not_made_again() {
    let (_t, cfg, mut app) = app_with_dir("# mine\n");
    let seen = editor(&mut app, None);
    choose(&mut app);
    let file = cfg.path().join("config.toml");
    fs::remove_file(&file).unwrap();
    run(&mut app);
    assert_eq!(seen.lock().unwrap()[0].1, None);
    assert!(!file.exists());
    let status = app.status.clone().unwrap_or_default();
    assert!(!status.contains(MADE), "{status}");
}

/// M1: an edit of a file that is there asks nothing of its folder.
#[test]
fn cfgedit_an_existing_file_needs_no_folder_to_be_made() {
    let (_t, base, mut app, file) = no_config();
    let dir = file.parent().unwrap().to_path_buf();
    fs::create_dir_all(&dir).unwrap();
    fs::write(&file, "# mine\n").unwrap();
    app.configure(Some(dir.clone()), Some("truecolor"));
    let seen = editor(&mut app, None);
    choose(&mut app);
    // nothing can be made there now
    fs::rename(&dir, base.path().join("moved")).unwrap();
    fs::write(&dir, "").unwrap();
    run(&mut app);
    assert_eq!(seen.lock().unwrap().len(), 1, "{:?}", app.status);
    assert!(dir.is_file());
    let kept = base.path().join("moved").join("config.toml");
    assert_eq!(fs::read_to_string(kept).unwrap(), "# mine\n");
}

/// L2: the note is for the reload the edit asked for.
#[test]
fn cfgedit_the_note_is_not_told_by_a_reload_already_running() {
    let (_t, _b, mut app, file) = no_config();
    editor(&mut app, None);
    choose(&mut app);
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::ConfigReload,
    });
    app.run_edit(|f| Ok(f()));
    let settings = config::reload_settings(file.parent()).ok().unwrap();
    tx.send(BgResult::Settings(Box::new(settings), false))
        .ok()
        .unwrap();
    app.tick();
    settle_task(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains(MADE), "{status}");
}

/// L2: a reload that dies takes its note with it.
#[test]
fn cfgedit_a_reload_that_dies_takes_its_note_with_it() {
    let (_t, _b, mut app, _file) = no_config();
    editor(&mut app, None);
    choose(&mut app);
    app.run_edit(|f| Ok(f()));
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    let task = app.task.as_mut().expect("the reload runs");
    assert!(matches!(task.kind, BgKind::ConfigReload));
    task.rx = rx;
    drop(tx);
    app.tick();
    assert!(app.task.is_none());
    app.reload_config();
    settle_task(&mut app);
    assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
}

/// L3: the editor ran and may have saved.
#[test]
fn cfgedit_a_failed_terminal_restore_still_reads_the_file_again() {
    let (_t, _c, mut app) = app_with_dir("");
    editor(&mut app, Some("[theme]\nclassic = \"dark\"\n"));
    choose(&mut app);
    app.run_edit(|f| {
        let _ = f();
        Err(std::io::Error::other("tty gone"))
    });
    settle_task(&mut app);
    assert_eq!(app.theme.name, "dark");
    let status = app.status.clone().unwrap();
    assert!(status.contains("터미널 복귀 실패: tty gone"), "{status}");
    assert!(status.contains("설정을 다시 읽었음"), "{status}");
}

#[cfg(unix)]
#[test]
fn cfgedit_a_file_that_may_not_be_written_is_asked_about_as_f4_does() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root");
        return;
    }
    let (_t, cfg, mut app) = app_with_dir("# mine\n");
    let seen = editor(&mut app, None);
    let file = cfg.path().join("config.toml");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    choose(&mut app);
    assert!(app.pending_edit.is_none());
    assert!(matches!(
        &app.dialog,
        Some((_, PendingAction::SudoEdit { path, session: None })) if *path == file
    ));
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "# mine\n");
}

#[test]
fn cfgedit_an_editor_that_does_not_start_leaves_an_existing_file() {
    let (_t, cfg, mut app) = app_with_dir("# mine\n");
    app.editor_vars = (None, Some("ed".into()));
    app.editor_runner =
        Arc::new(|argv: &[OsString]| crate::editor::told(argv, Err("no such program".into())));
    choose(&mut app);
    run(&mut app);
    let file = cfg.path().join("config.toml");
    assert_eq!(fs::read_to_string(file).unwrap(), "# mine\n");
}

/// L6
#[test]
fn cfgedit_a_folder_at_the_path_is_told_and_no_editor_runs() {
    let (_t, cfg, mut app) = app_with_dir("");
    let seen = editor(&mut app, None);
    let file = cfg.path().join("config.toml");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    choose(&mut app);
    assert!(!app.has_pending_edit());
    assert!(app.task.is_none() && app.dialog.is_none());
    assert!(seen.lock().unwrap().is_empty());
    let status = app.status.clone().unwrap_or_default();
    let want = format!("{}: 폴더라 편집할 수 없음", file.display());
    assert_eq!(status, want);
}

/// L6: the check of the file runs on the UI thread.
#[test]
fn cfgedit_it_waits_for_a_config_folder_that_has_not_answered() {
    let (_t, _c, mut app) = app_with_dir("");
    editor(&mut app, None);
    app.leave_favorites_unread();
    choose(&mut app);
    assert!(!app.has_pending_edit());
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("설정 폴더가 응답하지 않음"), "{status}");
}
