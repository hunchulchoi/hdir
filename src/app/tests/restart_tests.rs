//! HDIR-428: restart hdir from the menu, both folders kept.

use super::*;
use crate::app::Leaving;
use crate::restart;
use crate::restore::{Place, Program, Saved};
use crate::startup;

fn asked(app: &App) -> Option<(Leaving, String, String)> {
    match &app.dialog {
        Some((
            Dialog::Confirm { title, message, .. } | Dialog::Choice { title, message, .. },
            PendingAction::Quit { cd, .. },
        )) => Some((*cd, title.clone(), message.join(" "))),
        _ => None,
    }
}

fn app() -> (TempDir, App) {
    let (tmp, mut app) = fixture();
    app.settings.confirm_quit = true;
    (tmp, app)
}

/// (the guard against a held key is not what is tested)
fn restart_from_menu(app: &mut App) {
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('W'));
}

#[test]
fn the_menu_asks_and_yes_restarts() {
    let (_t, mut app) = app();
    restart_from_menu(&mut app);
    let (how, title, text) = asked(&app).expect("a question");
    assert_eq!((how, title.as_str()), (Leaving::Restart, "다시 시작"));
    assert_eq!(text, "hdir를 다시 시작할까요?");
    assert!(app.running && !app.restart_wanted());
    press(&mut app, KeyCode::Enter);
    assert!(!app.running && app.restart_wanted());
    assert!(app.cd_on_exit, "the shell follows the new one");
}

#[test]
fn no_keeps_hdir_running() {
    let (_t, mut app) = app();
    restart_from_menu(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.running && !app.restart_wanted());
}

#[test]
fn without_the_quit_question_it_restarts_at_once() {
    let (_t, mut app) = app();
    app.settings.confirm_quit = false;
    restart_from_menu(&mut app);
    assert!(!app.running && app.restart_wanted());
}

#[test]
fn a_quit_is_no_restart() {
    for action in [Action::Quit, Action::QuitNoCd] {
        let (_t, mut app) = app();
        app.settings.confirm_quit = false;
        app.panel_action(action);
        assert!(!app.running && !app.restart_wanted(), "{action:?}");
    }
}

#[test]
fn a_signal_during_the_question_ends_without_a_restart() {
    let (_t, mut app) = app();
    restart_from_menu(&mut app);
    app.terminate();
    assert!(!app.running && !app.restart_wanted() && !app.cd_on_exit);
}

#[test]
fn a_signal_or_an_error_after_the_answer_drops_the_restart() {
    for end in [App::terminate, App::abort_jobs] {
        let (_t, mut app) = app();
        app.quit(Leaving::Restart);
        end(&mut app);
        assert!(!app.restart_wanted());
    }
}

#[test]
fn closing_the_window_during_the_question_only_quits() {
    let (_t, mut app) = app();
    restart_from_menu(&mut app);
    app.request_quit();
    assert!(!app.running && !app.restart_wanted() && app.cd_on_exit);
}

#[test]
fn a_quit_key_during_the_question_quits() {
    let (_t, mut app) = app();
    restart_from_menu(&mut app);
    press(&mut app, KeyCode::F(10));
    assert!(!app.running && !app.restart_wanted());
}

#[test]
fn a_panel_on_a_server_or_in_an_archive_is_said_in_the_question() {
    let line = "서버·압축 파일·휴지통·찾은 목록을 보는 패널은 이 컴퓨터의 폴더로 돌아옵니다";
    let (t, mut app) = app();
    let zip =
        crate::archive_io::ArchiveSession::new(t.path().join("a.zip"), crate::archive::Kind::Zip);
    app.panels[1].location = Location::Archive(Arc::new(zip));
    restart_from_menu(&mut app);
    assert!(asked(&app).unwrap().2.ends_with(line));
}

#[test]
fn work_that_would_be_cut_short_refuses_it_and_cancel_all_restarts() {
    let (_t, mut app) = app();
    let (tx, rx) = mpsc::channel::<PermResult>();
    app.perm = Some(PermJob {
        row: BesideRow {
            id: 900,
            what: "a b.txt".into(),
        },
        cancel: Default::default(),
        rx,
    });
    restart_from_menu(&mut app);
    assert!(asked(&app).is_none() && app.quit_block.is_open() && app.running);
    let screen = draw_text(&mut app, 100, 30);
    assert!(screen.contains("다시 시작할 수 있습니다"), "{screen}");
    app.cancel_all_and_quit(Leaving::Restart, Context::Panel);
    assert!(app.running, "waits for the job");
    drop(tx);
    app.perm = None;
    app.tick();
    assert!(!app.running && app.restart_wanted());
}

#[test]
fn a_job_that_does_not_stop_is_asked_about_and_force_restarts() {
    let (_t, mut app) = app();
    let (_tx, rx) = mpsc::channel::<PermResult>();
    app.perm = Some(PermJob {
        row: BesideRow {
            id: 900,
            what: "a b.txt".into(),
        },
        cancel: Default::default(),
        rx,
    });
    app.give_up_on_jobs();
    restart_from_menu(&mut app);
    let (how, title, text) = asked(&app).expect("end by force?");
    assert_eq!((how, title.as_str()), (Leaving::Restart, "다시 시작"));
    assert!(text.contains("다시 시작할까요?"), "{text}");
    app.ask_guard = Duration::ZERO;
    press(&mut app, KeyCode::Left);
    // the red question waits for the keys to settle
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
    press(&mut app, KeyCode::Enter);
    assert!(!app.running && app.restart_wanted());
}

#[test]
fn the_shell_key_is_next_to_quit_in_the_trash_menu_too() {
    let leader = crate::leader::Leader::default();
    for ctx in [Context::Panel, Context::Trash] {
        assert_eq!(
            leader.path_text(ctx, Action::Restart).as_deref(),
            Some("\\ W")
        );
    }
    assert_eq!(Action::from_name("restart"), Some(Action::Restart));
}

/// A configured app that was handed `saved`, on `start`.
fn handed(start: &Path, config: &Path, saved: Saved, arg_given: bool) -> App {
    let mut app = App::new(start.to_path_buf(), start.to_path_buf());
    app.want_restore(Program::Terminal, arg_given);
    app.restore.handed = Some(saved);
    app.configure(Some(config.to_path_buf()), None);
    let began = Instant::now();
    while app.restore.pending.is_some() || app.panels.iter().any(|p| p.loading.is_some()) {
        assert!(began.elapsed() < Duration::from_secs(30), "restore");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app
}

#[test]
fn the_handed_place_is_taken_whatever_the_setting_and_the_arguments_say() {
    let t = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(t.path()).unwrap();
    let (left, right) = (root.join("왼 it's"), root.join("right dir"));
    let config = root.join("cfg");
    for dir in [&left, &right, &config] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(right.join("a b.txt"), "x").unwrap();
    fs::write(right.join("z.txt"), "x").unwrap();
    fs::write(config.join("config.toml"), "restore = false\n").unwrap();
    let saved = Saved {
        active: 1,
        panels: [
            Some(Place {
                dir: left.clone(),
                name: None,
            }),
            Some(Place {
                dir: right.clone(),
                name: Some("z.txt".into()),
            }),
        ],
        window: Some(crate::restore::Window::sized(20, 111, 33)),
    };
    for arg_given in [false, true] {
        let app = handed(&root, &config, saved.clone(), arg_given);
        assert_eq!([&app.panels[0].cwd, &app.panels[1].cwd], [&left, &right]);
        assert_eq!(app.active, 1);
        assert_eq!(app.panels[1].current().unwrap().name, "z.txt");
        assert_eq!(app.restore.window, saved.window);
        // the setting still says what is kept at the end
        assert_eq!(app.place_to_save(), None);
        // and the next restart hands on the same
        assert_eq!(app.place_now().panels, saved.panels);
        assert_eq!(app.place_now().active, 1);
    }
}

#[test]
fn the_end_hands_over_the_places_and_leaves_the_cwd_file_to_the_new_one() {
    let t = tempfile::tempdir().unwrap();
    let out = t.path().join("cwd it's.txt");
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.quit(Leaving::Restart);
    let code = startup::finish(&mut app, Some(&out), Ok(()));
    assert_eq!((code, app.exit_said), (0, false));
    assert!(!out.exists(), "the new process writes it at its end");
    let wanted = restart::wanted(&app, Some(&out)).unwrap();
    assert_eq!(wanted.cwd_file.as_deref(), Some(out.as_path()));
    let real = |p: &Path| crate::platform::canonicalize(p).unwrap();
    assert_eq!(real(wanted.active_dir.as_deref().unwrap()), real(t.path()));
    let saved = restart::handed_place(wanted.place.map(Into::into)).unwrap();
    assert_eq!(real(&saved.panels[0].as_ref().unwrap().dir), real(t.path()));
}

#[test]
fn a_hurried_end_or_an_error_writes_the_cwd_file_as_ever() {
    let t = tempfile::tempdir().unwrap();
    let out = t.path().join("cwd.txt");
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.quit(Leaving::Restart);
    let unasked = startup::Leave::Unasked;
    startup::finish_as(unasked, &|| false, &mut app, Some(&out), Ok(()));
    assert!(out.exists());
    fs::remove_file(&out).unwrap();
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.quit(Leaving::Restart);
    let failed = Err(anyhow::anyhow!("boom"));
    assert_eq!(startup::finish(&mut app, Some(&out), failed), 1);
    assert!(out.exists() && app.exit_said);
    assert_eq!(restart::wanted(&app, Some(&out)), None);
}

#[test]
fn the_update_messages_name_the_key() {
    let (_t, mut app) = app();
    assert!(
        app.restart_msg().ends_with("다시 시작하세요 (\\ W)"),
        "{}",
        app.restart_msg()
    );
    // no menu, no key named
    let off = crate::keymap::KeysConfig {
        leader_key: Some(toml::Value::Array(Vec::new())),
        ..Default::default()
    };
    app.settings.leader = crate::leader::build(&off, &app.settings.keymap).0;
    assert!(!app.settings.leader.enabled());
    assert!(app.restart_msg().ends_with("다시 시작하세요"));
}

#[test]
fn the_help_and_the_palette_have_it() {
    let leader = crate::leader::Leader::default();
    let km = crate::keymap::Keymap::preset("mdir").unwrap();
    let help = crate::screen::help_sections_with(&km, &leader);
    let text = format!("{help:?}");
    assert!(text.contains("hdir 다시 시작: \\\\ W"), "{text}");
    assert!(matches!(
        crate::palette::offer(Action::Restart),
        crate::palette::Offer::Yes
    ));
}

#[test]
fn an_archive_being_made_refuses_it_too() {
    let (_t, mut app) = app();
    app.settings.confirm_quit = false;
    let (_tx, rx) = mpsc::channel();
    app.pack = Some(PackJob {
        row: BesideRow {
            id: 901,
            what: "한글 it's.zip".into(),
        },
        cancel: Default::default(),
        rx,
        dest: PathBuf::from("한글 it's.zip"),
    });
    restart_from_menu(&mut app);
    assert!(app.running && app.quit_block.is_open() && !app.restart_wanted());
}

#[test]
fn the_window_closed_on_cancel_all_and_restart_asks_about_quitting() {
    let (_t, mut app) = app();
    let (_tx, rx) = mpsc::channel::<PermResult>();
    app.perm = Some(PermJob {
        row: BesideRow {
            id: 900,
            what: "a b.txt".into(),
        },
        cancel: Default::default(),
        rx,
    });
    restart_from_menu(&mut app);
    app.ask_cancel_all(Leaving::Restart, Context::Panel);
    let text = |app: &App| match &app.dialog {
        Some((Dialog::Choice { message, .. }, PendingAction::CancelAllQuit { cd, .. })) => {
            (*cd, message.join(" "))
        }
        _ => panic!("cancel all?"),
    };
    assert_eq!(text(&app).0, Leaving::Restart);
    assert!(text(&app).1.contains("다시 시작할까요?"));
    app.request_quit();
    assert_eq!(text(&app).0, Leaving::Cd);
    assert!(text(&app).1.contains("끝낼까요?"));
}

#[test]
fn a_bound_restart_key_asks_and_answers() {
    let (_t, mut app) = app();
    let keys: crate::keymap::KeysConfig = toml::from_str("[bind]\nrestart = \"F12\"").unwrap();
    app.settings.keymap = crate::keymap::build(&keys).0;
    press(&mut app, KeyCode::F(10));
    assert_eq!(asked(&app).unwrap().0, Leaving::Cd);
    press(&mut app, KeyCode::F(12));
    assert!(app.restart_wanted(), "the second key wins");
}

#[test]
fn the_trash_view_asks_to_restart_too() {
    let (_t, mut app, _fake) = fixture_trash();
    app.settings.confirm_quit = true;
    app.panel_action(Action::TrashView);
    restart_from_menu(&mut app);
    assert_eq!(asked(&app).unwrap().0, Leaving::Restart);
}
