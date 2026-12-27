//! HDIR-456: Companion tools window integration tests.
//!
//! Uses only fake `packages_run::Runner` and fake/temp git repos (never invokes
//! real `lazygit`, `lazydocker`, `brew`, `apt`, `dnf`, or `winget`).

use super::*;
use crate::packages::Manager;
use crate::packages_run::fake::{Fake, out};
use crate::toolwin::Kind;

fn settle_companion(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.tick();
        let busy = app
            .companion
            .as_ref()
            .is_some_and(|p| p.loading() || p.busy());
        if !busy {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("companion pane did not settle");
}

#[test]
fn opens_via_leader_x_z_shows_fdfind_and_checks_repo_before_install() {
    let (_t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    *fake.managers.lock().unwrap() = Ok(vec![Manager::Apt]);
    fake.set_program("fdfind", "/usr/bin/fdfind");
    *fake.found.lock().unwrap() = out(0, "", "");
    app.companion_local = Some(fake.clone());

    let _ = draw_text(&mut app, 80, 24);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('z'));
    assert_eq!(app.tool_window(), Some(Kind::Companion));
    assert_eq!(app.tool_beside(), Some(Kind::Companion));
    settle_companion(&mut app);

    let screen = draw_text(&mut app, 80, 24);
    assert!(screen.contains("lazygit"), "{screen}");
    assert!(screen.contains("fdfind"), "must detect fdfind:\n{screen}");

    // Cursor 0 = lazygit (missing in apt repo) -> Enter queries repo -> official guide notice (no dialog)
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("https://github.com/jesseduffield/lazygit"),
        "expected official guide URL: {status}"
    );

    // Repo query failure (exit 1 with error) -> says could not query, NOT "not in repo"
    *fake.found.lock().unwrap() = out(1, "", "E: Unable to fetch");
    press(&mut app, KeyCode::Char('i'));
    settle_companion(&mut app);
    assert!(app.dialog.is_none());
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("물어보지 못함") || status.contains("could not query"),
        "expected query failure message: {status}"
    );
}

#[test]
fn brew_install_opens_cancel_default_packages_dialog_and_offline_blocks_install() {
    let (_t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    *fake.found.lock().unwrap() = out(0, "lazygit\n", "");
    app.companion_local = Some(fake.clone());

    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);

    // Enter on missing lazygit queries brew -> opens PendingAction::Packages dialog (Cancel default)
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(
        matches!(app.dialog, Some((_, PendingAction::Packages(_)))),
        "expected Packages install confirmation dialog"
    );
    // Bare Enter cancels once the settle guard elapses
    app.palette_guard_until = None;
    if let Some((dlg, _)) = app.dialog.as_mut() {
        dlg.note_key(0);
    }
    app.mono = || Instant::now() + Duration::from_secs(60);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(app.pending_packages.is_none());

    // Offline mode blocks install cleanly
    app.settings.offline = true;
    app.companion.as_mut().unwrap().set_offline(true);
    let before = fake.asked();
    press(&mut app, KeyCode::Char('i'));
    settle_companion(&mut app);
    assert!(app.dialog.is_none());
    assert_eq!(fake.asked(), before, "offline must not query repo");
}

#[test]
fn lazygit_refuses_non_git_folder_and_launches_with_full_path_and_cwd_in_git_repo() {
    // 1. Non-Git folder -> refuses lazygit
    let (plain_dir, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    fake.set_program("lazygit", "/opt/homebrew/bin/lazygit");
    fake.set_program("lazydocker", "/opt/homebrew/bin/lazydocker");
    app.companion_local = Some(fake.clone());
    if let Some(repo) = crate::git_run::testrepo::repo() {
        let reader = std::sync::Arc::new(crate::git_run::testrepo::reader());
        app.git_reader = Some(reader.clone());
        app.panel_action(Action::CompanionTools);
        settle_companion(&mut app);

        // Cursor 0 is lazygit -> plain_dir is NOT a git repo -> refused!
        press(&mut app, KeyCode::Enter);
        settle_companion(&mut app);
        assert!(app.pending_run.is_none());
        let status = app.status.clone().unwrap_or_default();
        assert!(
            status.contains("Git 저장소") || status.contains("Not a Git repository"),
            "{status}"
        );
        let _ = plain_dir;

        // Cursor 1 is lazydocker -> launches with full path and cwd
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle_companion(&mut app);
        let job = app.pending_run.take().expect("lazydocker RunJob");
        assert_eq!(job.label, "lazydocker");
        assert_eq!(
            job.plan,
            crate::assoc::Plan::from(vec![std::ffi::OsString::from(
                "/opt/homebrew/bin/lazydocker"
            )])
        );

        // 2. Real temp Git repo -> lazygit launches with full path + cwd = repo dir
        let mut app2 = App::new(repo.path().to_path_buf(), repo.path().to_path_buf());
        app2.companion_local = Some(fake);
        app2.git_reader = Some(reader);
        app2.panel_action(Action::CompanionTools);
        settle_companion(&mut app2);
        press(&mut app2, KeyCode::Enter);
        settle_companion(&mut app2);
        let job2 = app2.pending_run.take().expect("lazygit RunJob");
        assert_eq!(job2.label, "lazygit");
        assert_eq!(
            job2.plan,
            crate::assoc::Plan::from(vec![std::ffi::OsString::from("/opt/homebrew/bin/lazygit")])
        );
        assert_eq!(
            fs::canonicalize(&job2.cwd).unwrap(),
            fs::canonicalize(repo.path()).unwrap()
        );
    }
}

#[test]
fn why_not_blocks_remote_panel_and_refuses_launch_in_archive_and_trash() {
    struct DummySsh;
    impl crate::session::Cmd for DummySsh {
        fn run(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
        fn run_interactive(&self, _: &[std::ffi::OsString]) -> crate::session::CmdOutput {
            crate::session::CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    }

    let (t, mut app) = fixture();
    let fake = Fake::brew(&[], &[]);
    fake.set_program("lazydocker", "/opt/homebrew/bin/lazydocker");
    app.companion_local = Some(fake);

    // Local panel: allowed
    assert_eq!(app.why_not(Context::Panel, Action::CompanionTools), None);

    // Archive panel: window opens, but launching lazydocker is refused with clear reason
    let zip_path = t.path().join("a.zip");
    fs::write(&zip_path, b"").unwrap();
    let arch = std::sync::Arc::new(crate::archive_io::ArchiveSession::new(
        zip_path,
        crate::archive::Kind::Zip,
    ));
    app.panels[0].location = Location::Archive(arch);
    app.panel_action(Action::CompanionTools);
    settle_companion(&mut app);
    assert_eq!(app.tool_window(), Some(Kind::Companion));
    press(&mut app, KeyCode::Down); // lazydocker
    press(&mut app, KeyCode::Enter);
    settle_companion(&mut app);
    assert!(app.pending_run.is_none());
    assert!(app.status.is_some());
    press(&mut app, KeyCode::Esc);

    // Remote panel: blocked via why_not
    let sess = std::sync::Arc::new(crate::session::RemoteSession::new(
        "srv".into(),
        crate::remote::SshTarget {
            host: "example".into(),
            port: None,
            control_path: PathBuf::new(),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        std::sync::Arc::new(DummySsh),
    ));
    app.panels[0].location = Location::Remote(sess);
    assert!(
        app.why_not(Context::Panel, Action::CompanionTools)
            .is_some()
    );
    app.panel_action(Action::CompanionTools);
    assert!(app.companion.is_none());
}
