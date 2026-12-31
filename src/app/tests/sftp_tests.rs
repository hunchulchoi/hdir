//! HDIR-505: a panel on a server without `sh`.

use super::git_pane::later;
use super::*;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeCmd, ok, sftp_session};
use crate::vfs::Location;

const NOT_YET: &str = "SFTP 서버에서는 아직 안 됨";
const NO_SH: &str = "이 서버에는 sh가 없어 쓸 수 없음";
const SERVERS: &str = "서버끼리는 바로 보낼 수 없음: 이 컴퓨터를 거쳐 두 번에 나눠 복사하세요";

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
    for a in [Delete, DeletePermanent, Rename, Mkdir, NewFile, Edit] {
        assert_eq!(why(&app, a), None, "{a:?}");
    }
    for a in [
        MultiRename,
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
        Copy,
        Move,
    ] {
        assert_eq!(why(&app, a), None, "{a:?}");
    }
    assert!(started(&cmd).is_empty());
}

#[test]
fn sftp_other_panel_refuses_what_would_write_there() {
    let (_t, mut app, _) = on_sftp(1);
    on(&mut app, "f.txt");
    assert_eq!(why(&app, Action::Unpack).as_deref(), Some(NOT_YET));
    for a in [Action::Copy, Action::Move] {
        assert_eq!(why(&app, a), None, "{a:?}");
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
    assert_eq!(why(&app, Action::Copy).as_deref(), Some(SERVERS));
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
        Action::Chmod,
        Action::Pack,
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
fn sftp_takes_no_drop() {
    let (t, mut app, cmd) = on_sftp(1);
    app.active = 1;
    app.dropped_files(vec![t.path().join("f.txt")]);
    while app.drop_is_checked() {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(started(&cmd).is_empty());
}

#[test]
fn sftp_copies_between_two_servers_are_refused() {
    let (_t, mut app, cmd) = on_sftp(1);
    let other = sftp_session(FakeCmd::new(|_| ok("")), &server_fs());
    app.panels[0].location = Location::Remote(other);
    app.panels[0].cwd = "/srv".into();
    app.start_job(JobKind::Copy, vec!["/srv/f.txt".into()], "/srv");
    assert_eq!(app.status.as_deref(), Some(SERVERS));
    assert!(app.job.is_none());
    assert!(started(&cmd).is_empty());
}

fn wait_done(app: &mut App) {
    wait_job(app);
    settle_loads(app);
}

fn names(app: &App, side: usize) -> Vec<String> {
    let entries = app.panels[side].entries.iter();
    entries.map(|e| e.name.clone()).collect()
}

#[test]
fn sftp_f5_sends_asks_and_brings_back() {
    let (t, mut app) = fixture();
    let cmd = FakeCmd::new(|_| ok(""));
    let fs_ = server_fs();
    app.cmd = cmd.clone();
    app.panels[1].location = Location::Remote(sftp_session(cmd.clone(), &fs_));
    app.panels[1].cwd = "/srv".into();
    app.reload_panel(1, None);
    settle_loads(&mut app);
    std::fs::write(t.path().join("f.txt"), "from here").unwrap();
    on(&mut app, "f.txt");
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_some(), "{:?}", app.status);
    press(&mut app, KeyCode::Enter);
    // there is one already: asked
    wait_dialog(&mut app);
    assert_eq!(fs_.file("/srv/f.txt").unwrap(), b"plain");
    press(&mut app, KeyCode::Char('o'));
    wait_done(&mut app);
    assert_eq!(fs_.file("/srv/f.txt").unwrap(), b"from here");
    // a new one shows in the panel without asking for it
    std::fs::write(t.path().join("new.txt"), "new").unwrap();
    app.reload_panel(0, None);
    settle_loads(&mut app);
    on(&mut app, "new.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_done(&mut app);
    assert!(names(&app, 1).contains(&"new.txt".to_string()));
    // and back, moved
    app.active = 1;
    on(&mut app, "adir");
    std::fs::remove_dir_all(t.path().join("adir")).unwrap();
    app.reload_panel(0, None);
    settle_loads(&mut app);
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_done(&mut app);
    assert!(t.path().join("adir/inner").exists(), "{:?}", app.status);
    assert!(fs_.node("/srv/adir").is_none());
    assert!(!names(&app, 1).contains(&"adir".to_string()));
    assert!(names(&app, 0).contains(&"adir".to_string()));
    assert!(started(&cmd).is_empty());
}

/// What is typed as the destination is a path of the server.
#[test]
fn sftp_typed_destination_is_taken_as_the_server_writes_it() {
    let (t, mut app) = fixture();
    let cmd = FakeCmd::new(|_| ok(""));
    let fs_ = FakeFs::new("/C:/Users/me", &[("/C:/srv/in/x", Node::File(Vec::new()))]);
    app.panels[1].location = Location::Remote(sftp_session(cmd.clone(), &fs_));
    app.panels[1].cwd = "/C:/srv".into();
    std::fs::write(t.path().join("f.txt"), "typed").unwrap();
    app.start_job(JobKind::Copy, vec![t.path().join("f.txt")], "C:\\srv\\in");
    wait_job(&mut app);
    assert_eq!(
        fs_.file("/C:/srv/in/f.txt").unwrap(),
        b"typed",
        "{:?}",
        app.status
    );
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
    assert_eq!(
        app.status.as_deref(),
        Some("win 연결됨 (SFTP: 파일만) · 나오기 \\ R x")
    );
}

/// The hdir settings of such a server are read over the same connection
/// (HDIR-543), and its favorites open in its panel.
#[test]
fn sftp_server_shows_its_own_favorites_and_theme() {
    let (_t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    app.reads_server_home = true;
    let cmd = FakeCmd::new(|_| ok(""));
    let at = "/C:/Users/me/AppData/Roaming/hdir";
    let file = |text: &str| Node::File(text.as_bytes().to_vec());
    let fs = FakeFs::new(
        "/C:/Users/me",
        &[
            ("/C:/work/a.txt", file("x")),
            (
                &format!("{at}/favorites.toml"),
                file("[[entries]]\npath = 'C:\\work'\n"),
            ),
            (
                &format!("{at}/config.toml"),
                file("[theme]\nclassic = \"nord\"\ndev = \"nord\"\n"),
            ),
        ],
    );
    let session = sftp_session(cmd.clone(), &fs);
    app.attach_remote(
        0,
        crate::session::Established {
            session: session.clone(),
            start: "/C:/Users/me".into(),
        },
    );
    // as long as it is read the panel looks as it did, and then as the
    // server's: no other theme comes between (HDIR-546)
    let ours = app.theme.name.clone();
    let looks = |app: &App| {
        let theme = app.panel_theme(0).name;
        assert!(theme == ours || theme == "nord", "{theme}");
    };
    {
        let _waits = fs.tree.lock().unwrap();
        looks(&app);
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while !app.server_home_seen[0] {
        assert!(Instant::now() < deadline, "not read");
        app.tick();
        looks(&app);
        std::thread::sleep(Duration::from_millis(2));
    }
    let status = app.status.clone().unwrap_or_default();
    assert!(
        status.contains("즐겨찾기 1") && status.contains("nord"),
        "{status}"
    );
    press(&mut app, KeyCode::F(11));
    let items = app.menu.as_ref().unwrap().menu.items.clone();
    assert_eq!(items[0], "1 /C:/work");
    press(&mut app, KeyCode::Char('1'));
    while app.panels[0].cwd != Path::new("/C:/work") {
        assert!(Instant::now() < deadline, "not gone to: {:?}", app.status);
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(started(&cmd).is_empty(), "no command");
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
    assert_eq!(app.why_not(Context::Viewer, Action::Edit), None);
    assert!(started(&cmd).is_empty());
}

// ---- step 4: making, naming, removing and saving

/// The panel on the server `fs`, in `/srv`.
fn writing() -> (TempDir, App, FakeFs) {
    let (t, mut app) = fixture();
    let cmd = FakeCmd::new(|_| ok(""));
    let fs = server_fs();
    let session = sftp_session(cmd.clone(), &fs);
    app.cmd = cmd;
    app.panels[0].location = Location::Remote(session);
    app.panels[0].cwd = "/srv".into();
    app.preview_debounce = Duration::ZERO;
    app.reload_panel(0, None);
    settle_loads(&mut app);
    (t, app, fs)
}

fn typed(app: &mut App, text: &str) {
    for _ in 0..40 {
        press(app, KeyCode::Backspace);
    }
    type_str(app, text);
    press(app, KeyCode::Enter);
    settle_loads(app);
}

#[test]
fn sftp_f7_new_file_rename_and_their_undo() {
    let (_t, mut app, fs) = writing();
    press(&mut app, KeyCode::F(7));
    typed(&mut app, "새 폴더");
    assert_eq!(app.status.as_deref(), Some("폴더 생성: 새 폴더"));
    assert!(matches!(fs.node("/srv/새 폴더"), Some(Node::Dir)));
    ctrl_z(&mut app);
    settle_loads(&mut app);
    assert!(fs.node("/srv/새 폴더").is_none(), "{:?}", app.status);

    press_mods(&mut app, KeyCode::F(7), KeyModifiers::SHIFT);
    typed(&mut app, "a 'b'.txt");
    assert_eq!(app.status.as_deref(), Some("파일 생성: a 'b'.txt"));
    assert_eq!(fs.file("/srv/a 'b'.txt"), Some(Vec::new()));

    on(&mut app, "f.txt");
    press(&mut app, KeyCode::F(2));
    typed(&mut app, "g \"h\".txt");
    assert_eq!(app.status.as_deref(), Some("이름 변경: g \"h\".txt"));
    assert_eq!(fs.file("/srv/g \"h\".txt"), Some(b"plain".to_vec()));
    ctrl_z(&mut app);
    settle_loads(&mut app);
    assert_eq!(
        fs.file("/srv/f.txt"),
        Some(b"plain".to_vec()),
        "{:?}",
        app.status
    );
    ctrl_z(&mut app);
    settle_loads(&mut app);
    assert!(fs.node("/srv/a 'b'.txt").is_none(), "{:?}", app.status);
}

#[test]
fn sftp_f8_asks_with_cancel_first_and_then_deletes() {
    let (_t, mut app, fs) = writing();
    on(&mut app, "adir");
    press(&mut app, KeyCode::F(8));
    assert_eq!(red_question(&app).0, 1, "Cancel is highlighted");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.task.is_none());
    assert!(fs.node("/srv/adir/inner").is_some());
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    settle_loads(&mut app);
    assert!(fs.node("/srv/adir").is_none(), "{:?}", app.status);
}

#[test]
fn sftp_delete_is_stopped_by_esc() {
    let (_t, mut app, fs) = writing();
    fs.tree.lock().unwrap().hang_remove = true;
    on(&mut app, "f.txt");
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    // (under way: the request that is never answered has gone out)
    let deadline = Instant::now() + Duration::from_secs(30);
    while fs.asked(13).is_empty() {
        assert!(Instant::now() < deadline, "never asked");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.task.is_some());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.status.as_deref(), Some("취소 중…"));
    settle_loads(&mut app);
    let status = app.status.clone().unwrap_or_default();
    assert_eq!(
        status,
        "삭제를 취소함: 1개 중 0개 지움 · 답이 오지 않은 1개는 지워졌을 수 있음"
    );
    assert!(app.dialog.is_none(), "a cancel is no failure");
}

/// F4 on `/srv/f.txt` with a new content, and the save begun.
#[cfg(unix)]
fn saving(app: &mut App) {
    app.editor_vars = (None, Some("ed".into()));
    super::ssh_panels::edit_with(app, Some("edited here"));
    on(app, "f.txt");
    press(app, KeyCode::F(4));
    settle_loads(app);
    app.run_edit(|f| Ok(f()));
}

#[cfg(unix)]
#[test]
fn sftp_save_that_leaves_its_upload_behind_names_it() {
    let (_t, mut app, fs) = writing();
    fs.tree.lock().unwrap().keeps = Some(".hdir-edit-");
    saving(&mut app);
    super::ssh_panels::wait_uploads(&mut app);
    assert_eq!(fs.file("/srv/f.txt"), Some(b"edited here".to_vec()));
    let status = app.status.clone().unwrap_or_default();
    assert!(status.starts_with("편집 완료: f.txt"), "{status}");
    assert!(status.contains("/srv/.hdir-edit-"), "{status}");
}

#[cfg(unix)]
#[test]
fn sftp_quitting_during_a_save_names_the_old_and_the_new_content() {
    let (_t, mut app, fs) = writing();
    // (the first goes beside the file, the second into it)
    fs.tree.lock().unwrap().hang_write = Some(1);
    saving(&mut app);
    let deadline = Instant::now() + Duration::from_secs(30);
    while fs.tree.lock().unwrap().writes < 2 {
        assert!(Instant::now() < deadline, "never written");
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut out = Vec::new();
    assert!(!app.quit_uploads(Duration::from_millis(30), &mut || None, &mut out));
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("덜 쓴 상태일 수 있음"), "{text}");
    assert!(text.contains("/srv/.hdir-edit-"), "{text}");
    let old = text.split("원래 내용의 사본: ").nth(1).expect(&text);
    let old = Path::new(old.lines().next().unwrap());
    assert_eq!(std::fs::read(old).unwrap(), b"plain");
    std::fs::remove_dir_all(old.parent().unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn sftp_f4_edits_a_copy_and_saves_it_back() {
    let (_t, mut app, fs) = writing();
    app.editor_vars = (None, Some("ed".into()));
    let seen = super::ssh_panels::edit_with(&mut app, Some("edited here"));
    for viewer in [false, true] {
        on(&mut app, "f.txt");
        if viewer {
            press(&mut app, KeyCode::F(3));
            let deadline = Instant::now() + Duration::from_secs(30);
            while app.viewer_load.is_some() {
                assert!(Instant::now() < deadline, "no viewer");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        press(&mut app, KeyCode::F(4));
        settle_loads(&mut app);
        assert!(app.has_pending_edit(), "{viewer}: {:?}", app.status);
        app.run_edit(|f| Ok(f()));
        super::ssh_panels::wait_uploads(&mut app);
        settle_loads(&mut app);
        if !viewer {
            assert_eq!(
                fs.file("/srv/f.txt"),
                Some(b"edited here".to_vec()),
                "{:?}",
                app.status
            );
            fs.tree
                .lock()
                .unwrap()
                .nodes
                .insert("/srv/f.txt".into(), Node::File(b"plain".to_vec()));
        }
    }
    assert_eq!(fs.file("/srv/f.txt"), Some(b"edited here".to_vec()));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// F4 on `/srv/<edited>`, whose editor writes `after` once it is run, and a
/// copy of `/srv/<copied>` that was begun while the editor is open; its first
/// read is never answered.
#[cfg(unix)]
fn copying_while_editing(
    edited: &str,
    copied: &str,
    after: Option<&'static str>,
) -> (TempDir, App, FakeFs, work::Work) {
    let (t, mut app, fs) = writing();
    for (path, node) in [
        ("only.txt", Node::File(b"plain".to_vec())),
        ("big.txt", Node::File(b"big".to_vec())),
        ("sub", Node::Dir),
        ("sub/in.txt", Node::File(b"plain".to_vec())),
    ] {
        let mut tree = fs.tree.lock().unwrap();
        tree.nodes.insert(format!("/srv/{path}"), node);
    }
    let look = |app: &mut App, dir: &Path, name: &str| {
        app.panels[0].cwd = dir.to_path_buf();
        app.reload_panel(0, None);
        settle_loads(app);
        on(app, name);
    };
    let file = Path::new("/srv").join(edited);
    app.editor_vars = (None, Some("ed".into()));
    super::ssh_panels::edit_with(&mut app, after);
    let name = file.file_name().unwrap().to_str().unwrap();
    look(&mut app, file.parent().unwrap(), name);
    press(&mut app, KeyCode::F(4));
    settle_loads(&mut app);
    let editor = app.edit_work().expect("an editor");
    look(&mut app, Path::new("/srv"), copied);
    let reads = || fs.tree.lock().unwrap().reads;
    let before = reads();
    fs.tree.lock().unwrap().hang_read = Some(0);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(30);
    while reads() == before {
        assert!(Instant::now() < deadline, "never read: {:?}", app.status);
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    fs.tree.lock().unwrap().hang_read = None;
    // (what the copy told before that read is taken in)
    app.tick();
    assert!(app.job.is_some());
    (t, app, fs, editor)
}

/// In `hdir-gui` the editor runs in a box and a copy can start meanwhile. A
/// save writes into the file itself: it waits until that copy is done.
#[cfg(unix)]
#[test]
fn sftp_save_waits_for_the_copy_that_reads_the_file() {
    for (edited, copied) in [("only.txt", "only.txt"), ("sub/in.txt", "sub")] {
        let (_t, mut app, fs, editor) = copying_while_editing(edited, copied, Some("mine"));
        app.run_here(Some(editor), |f| Ok(f()));
        let name = edited.rsplit('/').next().unwrap();
        let told = format!("저장 기다림: {name} (도는 작업이 끝나면 올림)");
        assert_eq!(app.status.as_deref(), Some(told.as_str()));
        // the line that tells how far the copy is says it as well
        assert_eq!(app.with_queue_note("x".into()), "x · 저장 기다림");
        for _ in 0..100 {
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        let there = format!("/srv/{edited}");
        assert!(app.has_uploads(), "{copied}");
        assert_eq!(fs.file(&there), Some(b"plain".to_vec()), "{copied}");
        stop_job(&mut app);
        super::ssh_panels::wait_uploads(&mut app);
        assert_eq!(fs.file(&there), Some(b"mine".to_vec()), "{copied}");
        assert!(!app.with_queue_note("x".into()).contains("저장"));
    }
}

/// hdir breaks down while a save waits: what is on the server stays whole,
/// and the edited copy is kept.
#[cfg(unix)]
#[test]
fn sftp_save_that_waits_is_not_begun_when_hdir_breaks_down() {
    let (_t, mut app, fs, editor) = copying_while_editing("only.txt", "only.txt", Some("mine"));
    app.run_here(Some(editor), |f| Ok(f()));
    // as the unwinding does
    let mut save = app.uploads.pop().unwrap();
    save.hold = None;
    let done = save.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(done.result.is_err());
    assert_eq!(fs.file("/srv/only.txt"), Some(b"plain".to_vec()));
    let kept = done.kept.unwrap();
    assert_eq!(std::fs::read(&kept).unwrap(), b"mine");
    // (only what is empty by then)
    std::fs::remove_file(&kept).unwrap();
    std::fs::remove_dir(kept.parent().unwrap()).unwrap();
    stop_job(&mut app);
}

#[cfg(unix)]
#[test]
fn sftp_save_does_not_wait_for_a_copy_of_something_else() {
    let (_t, mut app, fs, editor) = copying_while_editing("only.txt", "big.txt", Some("mine"));
    app.run_here(Some(editor), |f| Ok(f()));
    super::ssh_panels::wait_uploads(&mut app);
    assert_eq!(fs.file("/srv/only.txt"), Some(b"mine".to_vec()));
    assert!(app.job.is_some(), "still copying");
    stop_job(&mut app);
}

/// Nothing is written: nothing is waited for.
#[cfg(unix)]
#[test]
fn sftp_edit_without_a_change_does_not_wait_for_the_copy() {
    let (_t, mut app, fs, editor) = copying_while_editing("only.txt", "only.txt", None);
    app.run_here(Some(editor), |f| Ok(f()));
    super::ssh_panels::wait_uploads(&mut app);
    let told = "편집 완료: only.txt (변경 없음)";
    assert_eq!(app.status.as_deref(), Some(told));
    assert_eq!(fs.file("/srv/only.txt"), Some(b"plain".to_vec()));
    assert!(app.job.is_some(), "still copying");
    stop_job(&mut app);
}

/// At the end the save goes on at once: it is not lost.
#[cfg(unix)]
#[test]
fn sftp_quitting_does_not_lose_a_save_that_waits() {
    let (_t, mut app, fs, editor) = copying_while_editing("only.txt", "only.txt", Some("mine"));
    app.run_here(Some(editor), |f| Ok(f()));
    let mut out = Vec::new();
    // (the order of `startup::finish`: the copy is stopped first)
    app.quit_jobs(Duration::from_secs(30), &mut out);
    assert!(app.job.as_ref().is_none_or(|j| j.handle.is_finished()));
    assert!(app.quit_uploads(Duration::from_secs(30), &mut || None, &mut out));
    assert_eq!(fs.file("/srv/only.txt"), Some(b"mine".to_vec()));
}

/// A Windows server, which has its drives below `/`.
#[test]
fn tree_of_an_sftp_server_shows_its_drives_and_goes_into_them() {
    let (_t, mut app) = fixture();
    let cmd = FakeCmd::new(|_| ok(""));
    let fs = FakeFs::new(
        "/C:/Users/me",
        &[
            ("/C:/Users/me/doc", Node::Dir),
            ("/C:/Users/me/a.txt", Node::File(Vec::new())),
            ("/D:/data", Node::Dir),
        ],
    );
    app.cmd = cmd.clone();
    app.panels[0].location = Location::Remote(sftp_session(cmd, &fs));
    app.panels[0].cwd = "/C:/Users/me".into();
    app.tree_reader = Arc::new(|p: &Path, _| panic!("read here: {}", p.display()));
    app.reload_panel(0, None);
    settle_loads(&mut app);
    alt_f10(&mut app);
    settle_tree(&mut app);
    let want = [
        "/",
        "/C:",
        "/C:/Users",
        "/C:/Users/me",
        "/C:/Users/me/doc",
        "/D:",
    ];
    let shown = |app: &App| -> Vec<PathBuf> {
        let rows = app.tree.as_ref().unwrap().rows();
        rows.iter().map(|r| r.path.clone()).collect()
    };
    assert_eq!(shown(&app), want.map(PathBuf::from));
    press(&mut app, KeyCode::End);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), Path::new("/D:"));
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    assert!(shown(&app).contains(&PathBuf::from("/D:/data")));
    press(&mut app, KeyCode::Enter);
    settle_loads(&mut app);
    assert_eq!(app.active_panel().cwd, Path::new("/D:"));
    assert!(app.active_panel().entries.iter().any(|e| e.name == "data"));
}

/// The wiki of a Windows server is shown in its panel (HDIR-544) and only
/// read; the keys that write say what to do instead.
#[test]
fn windows_server_shows_its_wiki_and_writes_nothing() {
    let at = "/C:/Users/me/AppData/Roaming/hdir/wiki";
    let text = |text: &str| Node::File(text.as_bytes().to_vec());
    let page = format!("{at}/pages/C/Work.md");
    let with = FakeFs::new(
        "/C:/Users/me",
        &[("/C:/Work/a.txt", text("x")), (&page, text("# 배포안내\n"))],
    );
    let without = FakeFs::new(
        "/C:/Users/me",
        &[("/C:/Work/a.txt", text("x")), ("/C:/Work/b/c", text("x"))],
    );
    for (fs, there) in [(with, true), (without, false)] {
        let (_t, mut app) = fixture();
        let cmd = FakeCmd::new(|_| ok(""));
        app.cmd = cmd.clone();
        app.enable_wiki();
        app.panels[0].location = Location::Remote(sftp_session(cmd.clone(), &fs));
        let deadline = Instant::now() + Duration::from_secs(60);
        for cwd in ["/C:/Work", "/C:/Users/me", "/C:/Work"] {
            app.panels[0].cwd = cwd.into();
            app.reload_panel(0, None);
            settle_loads(&mut app);
            loop {
                app.tick();
                let read = app.active_third_wiki().is_some();
                let scanned = (app.wiki.scopes.values()).any(|s| s.index().is_some());
                if scanned && (read || !there || cwd != "/C:/Work") {
                    break;
                }
                assert!(Instant::now() < deadline, "no wiki in {cwd}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let asked = |fs: &FakeFs| {
            let tree = fs.tree.lock().unwrap();
            let log = tree.log.iter().filter(|(_, p)| p.starts_with(at));
            log.cloned().collect::<Vec<_>>()
        };
        if !there {
            assert_eq!(asked(&fs).len(), 1, "one question, not one a folder");
            continue;
        }
        let wiki = app.active_third_wiki().unwrap();
        assert!(wiki.doc.clean_source.contains("배포안내"));
        app.toggle_wiki();
        for key in [4, 7, 8] {
            let why = app.wiki_why_not(crate::leader::Cmd::Key(key)).unwrap();
            assert!(why.contains("F4"), "{why}");
        }
        // of the page on screen, and of one pinned in the index
        for pinned in [false, true] {
            if pinned {
                press(&mut app, KeyCode::Char(']'));
                press(&mut app, KeyCode::Enter);
                assert!(app.wiki.pinned_scope.is_some());
            }
            for key in ['a', 'e', 'd'] {
                press(&mut app, KeyCode::Char(key));
                assert!(app.dialog.is_none() && app.waiting_wiki_edit.is_none());
                assert!(app.wiki.preparing.is_empty(), "{key}: a worker started");
                let screen = screen_text(&mut app);
                assert!(screen.contains("읽기만"), "{key} {pinned}: {screen}");
            }
        }
        // from the index to the folder of a page
        app.panels[0].cwd = "/C:/Users/me".into();
        app.reload_panel(0, None);
        settle_loads(&mut app);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char('o'));
        while app.panels[0].cwd != Path::new("/C:/Work") {
            assert!(Instant::now() < deadline, "not gone to: {:?}", app.status);
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        let writes = |kind: u8| matches!(kind, 6 | 9 | 10 | 13 | 14 | 15 | 18 | 20 | 200);
        assert!(!asked(&fs).iter().any(|(kind, _)| writes(*kind)));
        assert!(started(&cmd).is_empty(), "no command");
    }
}

/// HDIR-541: a Windows server has PowerShell for the monitor, and nothing for
/// the other windows.
#[test]
fn windows_server_opens_the_monitor_and_no_other_window() {
    let (_t, mut app, _) = on_sftp(0);
    let cmd = crate::testutil::FakeStreamCmd::new();
    let child = cmd.child();
    let fs = FakeFs::new(
        "/C:/Users/me",
        &[("/C:/Users/me/a", Node::File(Vec::new()))],
    );
    let session = crate::testutil::sftp_session_on(cmd.clone(), &fs);
    app.panels[0].location = Location::Remote(session);
    app.panels[0].cwd = "/C:/Users/me".into();
    app.reload_panel(0, None);
    settle_loads(&mut app);
    on(&mut app, "a");
    app.set_host(crate::host_name::Host::new("macOS", "macbook"));
    let top = draw_app(&mut app, 120, 30).remove(0);
    assert!(top.starts_with(" Windows "), "{top}");
    app.set_host(None);
    assert_eq!(why(&app, Action::Monitor), None);
    for a in [Action::SystemMonitor, Action::Docker, Action::Services] {
        assert_eq!(why(&app, a).as_deref(), Some(NO_SH), "{a:?}");
    }
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some(), "{:?}", app.status);
    // in the colours of that server's panel
    let shown = app.tool_theme(crate::toolwin::Kind::Monitor).name;
    assert_eq!(shown, app.panel_theme(0).name);
    assert_ne!(shown, app.theme.name);
    child.stdout(
        "@@hdir:clock\n5\n@@hdir:mem\n10\t4\n@@hdir:ps\n7\t1\t9\tworker\t5\n8\t1\t2\tlsass\t5\n@@hdir:own\n3\n@@hdir:end\n"
            .as_bytes(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while (app.monitor.as_ref().unwrap().snapshot()).is_none_or(|s| s.procs.is_empty()) {
        assert!(Instant::now() < deadline, "no sample");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    // past the system, which asks the server and is given up
    let system = cmd.child();
    press(&mut app, KeyCode::Char(']'));
    while cmd.argvs.lock().unwrap().len() < 2 {
        assert!(Instant::now() < deadline, "not asked");
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Char(']'));
    system.wait_killed();
    press(&mut app, KeyCode::Char('>'));
    // one that Windows needs is not asked about
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Char('d'));
    assert!(app.dialog.is_none() && app.status.is_some());
    // the other: by force, and a bare Enter leaves it alone
    press(&mut app, KeyCode::Home);
    for ends in [false, true] {
        press(&mut app, KeyCode::Char('d'));
        let screen = screen_text(&mut app);
        assert!(screen.contains("강제로 끝냅니다"), "{screen}");
        later(&mut app);
        if ends {
            let end = cmd.child();
            end.stdout(b"@@hdir:ended\n");
            end.end(Some(0));
            press(&mut app, KeyCode::Left);
            later(&mut app);
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        while app.monitor.as_ref().unwrap().busy() {
            assert!(Instant::now() < deadline, "no answer");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(cmd.argvs.lock().unwrap().len(), 2 + usize::from(ends));
    }
    press(&mut app, KeyCode::Char('q'));
    assert!(app.monitor.is_none());
    child.wait_killed();
}

// ---- HDIR-568: a delete over SFTP in the journal ----

/// `/srv` with an empty folder `edir` and a file `zz.txt` more; `edir`,
/// `f.txt` and `zz.txt` are selected.
fn three_to_delete() -> (TempDir, App, FakeFs, TempDir) {
    let (t, mut app, fs) = writing();
    {
        let mut tree = fs.tree.lock().unwrap();
        tree.nodes.insert("/srv/edir".into(), Node::Dir);
        tree.nodes
            .insert("/srv/zz.txt".into(), Node::File(Vec::new()));
    }
    app.reload_panel(0, None);
    settle_loads(&mut app);
    for name in ["edir", "f.txt", "zz.txt"] {
        on(&mut app, name);
        press(&mut app, KeyCode::Char(' '));
    }
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    (t, app, fs, cfg)
}

/// Each item of the one record, with its result.
fn deleted(app: &mut App, cfg: &TempDir) -> Vec<(String, String)> {
    assert!(app.flush_journal(Duration::from_secs(600)));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    let got = crate::journal::read_report(cfg.path(), 30, now).entries;
    assert_eq!(got.len(), 1, "{got:#?}");
    assert_eq!(got[0].op, crate::journal::Op::Delete);
    let mut items: Vec<_> = got[0]
        .items
        .iter()
        .map(|i| (i.name.shown(), i.result.clone()))
        .collect();
    items.sort();
    items
}

fn results(of: [&str; 3]) -> Vec<(String, String)> {
    ["edir", "f.txt", "zz.txt"]
        .iter()
        .zip(of)
        .map(|(n, r)| (n.to_string(), r.to_string()))
        .collect()
}

/// Press delete and wait until the server holds the REMOVE unanswered.
fn delete_and_hang(app: &mut App, fs: &FakeFs) {
    fs.tree.lock().unwrap().hang_remove = true;
    press(app, KeyCode::F(8));
    answer_delete(app);
    let deadline = Instant::now() + Duration::from_secs(30);
    while fs.asked(13).is_empty() {
        assert!(Instant::now() < deadline, "never asked");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn journal_a_delete_over_sftp_stopped_by_esc_is_recorded() {
    let (_t, mut app, fs, cfg) = three_to_delete();
    delete_and_hang(&mut app, &fs);
    press(&mut app, KeyCode::Esc);
    settle_loads(&mut app);
    assert_eq!(
        deleted(&mut app, &cfg),
        results(["ok", "partial", "failed"])
    );
}

#[test]
fn journal_a_delete_over_sftp_still_running_at_quit_is_recorded() {
    let (_t, mut app, fs, cfg) = three_to_delete();
    delete_and_hang(&mut app, &fs);
    app.terminate();
    app.quit_jobs(Duration::from_millis(100), &mut Vec::new());
    assert_eq!(
        deleted(&mut app, &cfg),
        results(["ok", "partial", "failed"])
    );
}

#[test]
fn journal_a_delete_over_sftp_that_failed_records_what_is_gone() {
    let (_t, mut app, fs, cfg) = three_to_delete();
    {
        // one of the two files in the folder can not be removed
        let mut tree = fs.tree.lock().unwrap();
        for name in ["/srv/edir/gone", "/srv/edir/held"] {
            tree.nodes.insert(name.into(), Node::File(Vec::new()));
        }
        tree.denied.push("/srv/edir/held".into());
    }
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    settle_loads(&mut app);
    assert_eq!(deleted(&mut app, &cfg), results(["partial", "ok", "ok"]));
}

#[test]
fn journal_records_once_what_is_made_and_renamed_over_sftp() {
    use crate::journal::Op;
    let (_t, mut app, _fs) = writing();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    press(&mut app, KeyCode::F(7));
    typed(&mut app, "새 폴더");
    press_mods(&mut app, KeyCode::F(7), KeyModifiers::SHIFT);
    typed(&mut app, "빈 파일");
    on(&mut app, "f.txt");
    press(&mut app, KeyCode::F(2));
    typed(&mut app, "g.txt");
    assert!(app.flush_journal(Duration::from_secs(600)));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    let got = crate::journal::read_report(cfg.path(), 30, now).entries;
    let ops: Vec<Op> = got.iter().map(|g| g.op).collect();
    assert_eq!(ops, [Op::Rename, Op::NewFile, Op::Mkdir], "{got:#?}");
    for entry in &got {
        let place = entry.src.as_ref().or(entry.dst.as_ref()).unwrap();
        assert_eq!(
            (place.kind.as_str(), place.dir.shown().as_str()),
            ("remote", "/srv")
        );
        assert!(place.host.is_some());
    }
}
