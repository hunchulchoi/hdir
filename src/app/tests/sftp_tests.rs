//! HDIR-505: a panel on a server without `sh`.

use super::*;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeCmd, ok, sftp_session};
use crate::vfs::Location;

const NOT_YET: &str = "SFTP 서버에서는 아직 안 됨";
const NO_SH: &str = "이 서버에는 sh가 없어 쓸 수 없음";

fn server_fs() -> FakeFs {
    FakeFs::new(
        "/srv",
        &[
            (
                "/srv/.env",
                Node::File(b"API_KEY=sftp_secret_42\n".to_vec()),
            ),
            ("/srv/app.conf", Node::Link(".env")),
            ("/srv/adir/inner", Node::File(Vec::new())),
            ("/srv/f.txt", Node::File(b"plain".to_vec())),
        ],
    )
}

/// The panel `side` of the usual fixture on an SFTP server.
fn on_sftp(side: usize) -> (TempDir, App, Arc<FakeCmd>) {
    let (t, mut app) = fixture();
    let cmd = FakeCmd::new(|_| ok(""));
    let session = sftp_session(cmd.clone(), &server_fs());
    app.cmd = cmd.clone();
    app.panels[side].location = Location::Remote(session);
    app.panels[side].cwd = "/srv".into();
    app.preview_debounce = Duration::ZERO;
    app.reload_panel(side, None);
    settle_loads(&mut app);
    (t, app, cmd)
}

fn settle_loads(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.task.is_some() || app.panels.iter().any(|p| p.loading.is_some()) {
        assert!(Instant::now() < deadline, "did not settle");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn on(app: &mut App, name: &str) {
    let p = &mut app.panels[app.active];
    p.cursor = p.entries.iter().position(|e| e.name == name).unwrap();
}

fn why(app: &App, action: Action) -> Option<String> {
    app.why_not(Context::Panel, action)
}

fn started(cmd: &Arc<FakeCmd>) -> Vec<Vec<String>> {
    cmd.log.lock().unwrap().clone()
}

#[test]
fn sftp_panel_says_why_each_action_is_dim() {
    use Action::*;
    let (_t, mut app, cmd) = on_sftp(0);
    on(&mut app, "f.txt");
    for a in [
        Copy,
        Move,
        Delete,
        DeletePermanent,
        Rename,
        MultiRename,
        Mkdir,
        NewFile,
        Edit,
        Chmod,
        Chown,
        ToggleExec,
        MakeSymlink,
        Pack,
        Unpack,
    ] {
        assert_eq!(why(&app, a).as_deref(), Some(NOT_YET), "{a:?}");
    }
    for a in [
        Subshell,
        PanelShell,
        FollowLog,
        FindFiles,
        DiskUsage,
        SystemMonitor,
        Monitor,
        Docker,
        Services,
        Packages,
        Cron,
        Plugins,
        Checksum,
        CompareChecksum,
        OpenTerminal,
    ] {
        assert_eq!(why(&app, a).as_deref(), Some(NO_SH), "{a:?}");
    }
    for a in [
        View,
        OpenWith,
        Properties,
        Reload,
        Enter,
        Parent,
        ToggleHidden,
        GoHome,
        GoToPath,
        CopyPath,
        CommandLine,
        QuickView,
    ] {
        assert_eq!(why(&app, a), None, "{a:?}");
    }
    assert!(started(&cmd).is_empty());
}

#[test]
fn sftp_other_panel_refuses_what_would_write_there() {
    let (_t, mut app, _) = on_sftp(1);
    on(&mut app, "f.txt");
    for a in [Action::Copy, Action::Move, Action::Unpack] {
        assert_eq!(why(&app, a).as_deref(), Some(NOT_YET), "{a:?}");
    }
    for a in [
        Action::Rename,
        Action::Delete,
        Action::Mkdir,
        Action::Subshell,
    ] {
        assert_ne!(why(&app, a).as_deref(), Some(NOT_YET), "{a:?}");
        assert_ne!(why(&app, a).as_deref(), Some(NO_SH), "{a:?}");
    }
    // server to server goes through this computer
    let other = sftp_session(FakeCmd::new(|_| ok("")), &server_fs());
    app.panels[0].location = Location::Remote(other);
    assert_eq!(why(&app, Action::Copy).as_deref(), Some(NO_SH));
}

#[test]
fn sftp_keys_start_nothing_and_say_why() {
    let (_t, mut app, cmd) = on_sftp(0);
    for action in [
        Action::Subshell,
        Action::PanelShell,
        Action::Monitor,
        Action::SystemMonitor,
        Action::Docker,
        Action::Delete,
        Action::Mkdir,
    ] {
        on(&mut app, "f.txt");
        app.status = None;
        app.panel_action(action);
        assert!(app.status.is_some(), "{action:?}");
        assert!(app.dialog.is_none(), "{action:?}");
        assert!(app.pending_shell.is_none(), "{action:?}");
        assert!(app.pending_monitor.is_none(), "{action:?}");
        assert!(
            app.monitor.is_none() && app.shell_pane.is_none(),
            "{action:?}"
        );
    }
    // the ways past the menus
    app.status = None;
    app.toggle_monitor();
    assert!(app.monitor.is_none());
    assert_eq!(app.status.as_deref(), Some(NO_SH));
    assert!(started(&cmd).is_empty());
}

#[test]
fn sftp_command_line_moves_and_runs_nothing() {
    let (_t, mut app, cmd) = on_sftp(0);
    app.run_command_line("ls -l");
    assert!(app.pending_shell.is_none());
    assert_eq!(app.status.as_deref(), Some(NO_SH));
    app.run_command_line("cd adir");
    settle_loads(&mut app);
    assert_eq!(app.panels[0].cwd, std::path::PathBuf::from("/srv/adir"));
    assert!(started(&cmd).is_empty());
}

/// A path as Windows writes it, also one that a shell would not take.
#[test]
fn sftp_cd_takes_a_windows_path_as_it_is_written() {
    let (_t, mut app) = fixture();
    let cmd = FakeCmd::new(|_| ok(""));
    let fs = FakeFs::new(
        "/C:/Users/me",
        &[
            ("/C:/Users/me/docs/f.txt", Node::File(Vec::new())),
            ("/C:/Program Files (x86)/$app/f.txt", Node::File(Vec::new())),
        ],
    );
    app.panels[0].location = Location::Remote(sftp_session(cmd.clone(), &fs));
    app.panels[0].cwd = "/C:/Users/me".into();
    for (line, want) in [
        ("cd C:\\Users\\me\\docs", "/C:/Users/me/docs"),
        ("cd ..", "/C:/Users/me"),
        ("cd docs\\", "/C:/Users/me/docs"),
        ("cd \"C:\\Program Files (x86)\"", "/C:/Program Files (x86)"),
        ("cd C:\\", "/C:"),
        (
            "cd C:\\Program Files (x86)\\$app",
            "/C:/Program Files (x86)/$app",
        ),
        ("cd ~\\docs", "/C:/Users/me/docs"),
        ("cd", "/C:/Users/me"),
    ] {
        app.run_command_line(line);
        settle_loads(&mut app);
        assert_eq!(app.panels[0].cwd, PathBuf::from(want), "{line}");
    }
    app.run_command_line("cdx");
    assert_eq!(app.status.as_deref(), Some(NO_SH));
    assert!(started(&cmd).is_empty() && app.pending_shell.is_none());
}

#[test]
fn sftp_takes_no_copy_from_elsewhere() {
    let (t, mut app, cmd) = on_sftp(1);
    let file = t.path().join("f.txt");
    app.start_job(JobKind::Copy, vec![file], "/srv");
    assert_eq!(app.status.as_deref(), Some(NOT_YET));
    assert!(app.job.is_none() && app.pending_conflict.is_none());
    app.active = 1;
    app.status = None;
    app.dropped_files(vec![t.path().join("f.txt")]);
    while app.drop_is_checked() {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(started(&cmd).is_empty());
}

#[test]
fn sftp_connect_message_says_files_only() {
    let (_t, mut app) = fixture();
    let session = sftp_session(FakeCmd::new(|_| ok("")), &server_fs());
    app.attach_remote(
        0,
        crate::session::Established {
            session,
            start: "/srv".into(),
        },
    );
    assert_eq!(app.status.as_deref(), Some("win 연결됨 (SFTP: 파일만)"));
}

/// Such a server cannot be asked for its hdir settings (HDIR-500): that is no
/// failure to be written down at every connection.
#[test]
fn sftp_server_is_not_asked_for_its_hdir_settings() {
    let (_t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    app.reads_server_home = true;
    let cmd = FakeCmd::new(|_| ok(""));
    let session = sftp_session(cmd.clone(), &server_fs());
    assert!(!app.read_server_home(&session), "nothing was started");
    app.attach_remote(
        0,
        crate::session::Established {
            session: session.clone(),
            start: "/srv".into(),
        },
    );
    app.tick();
    assert!(session.server_home().is_none() && started(&cmd).is_empty());
    assert!(app.flush_failure_log(Duration::from_secs(60)));
    assert!(crate::failure_log::read(cfg.path()).is_empty());
}

#[test]
fn sftp_env_file_behind_a_link_is_masked_in_quick_view_and_viewer() {
    let (_t, mut app, cmd) = on_sftp(0);
    on(&mut app, "app.conf");
    app.panel_action(Action::QuickView);
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.preview_shown().is_none() {
        assert!(Instant::now() < deadline, "no preview");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    let seen = draw_text(&mut app, 100, 30);
    assert!(seen.contains("API_KEY="), "{seen}");
    assert!(!seen.contains("sftp_secret_42"), "{seen}");
    press(&mut app, KeyCode::F(3));
    while app.viewer_load.is_some() {
        assert!(Instant::now() < deadline, "no viewer");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    let seen = draw_text(&mut app, 100, 30);
    assert!(seen.contains("API_KEY="), "{seen}");
    assert!(!seen.contains("sftp_secret_42"), "{seen}");
    // the viewer's edit key
    assert_eq!(
        app.why_not(Context::Viewer, Action::Edit).as_deref(),
        Some(NOT_YET)
    );
    assert!(started(&cmd).is_empty());
}
