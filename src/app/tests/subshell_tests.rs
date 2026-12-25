//! HDIR-349: the person's own shell, opened in the active panel's folder.
//! The launcher is a fake: no shell and no ssh is run.

use std::sync::Mutex;

#[cfg(unix)]
use super::ssh_panels::{connect_prod, env as ssh_env, out, script};
use super::*;
use crate::launcher::{Launcher, TargetOs};

#[derive(Debug, Clone, PartialEq)]
struct Call {
    argv: Vec<OsString>,
    cwd: PathBuf,
    env: Vec<(OsString, OsString)>,
}

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Call>>,
    said: Mutex<Vec<String>>,
    spawned: Mutex<Vec<PathBuf>>,
    keys_waited: Mutex<usize>,
    /// What the shell ends with.
    end: Mutex<Option<Result<i32, String>>>,
}

impl Launcher for Fake {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("a shell is run with its environment")
    }
    fn spawn_detached(&self, _: &[OsString], cwd: &Path) -> Result<(), String> {
        self.spawned.lock().unwrap().push(cwd.to_path_buf());
        Ok(())
    }
    fn wait_key(&self) {
        *self.keys_waited.lock().unwrap() += 1;
    }
    fn say(&self, line: &str) {
        self.said.lock().unwrap().push(line.into());
    }
    fn run_shell_env(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        self.calls.lock().unwrap().push(Call {
            argv: argv.to_vec(),
            cwd: cwd.to_path_buf(),
            env: env.to_vec(),
        });
        self.end.lock().unwrap().clone().unwrap_or(Ok(0))
    }
}

fn faked(app: &mut App) -> Arc<Fake> {
    let fake = Arc::new(Fake::default());
    app.launcher = fake.clone();
    app.shell_path = OsString::from("/bin/zsh");
    fake
}

fn open(app: &mut App) {
    app.panel_action(Action::Subshell);
}

fn run(app: &mut App) {
    app.run_shell(|f| Ok(f()));
}

/// Until both panels show what is there now.
fn settle(app: &mut App) {
    let start = Instant::now();
    while app.panels.iter().any(|p| p.loading.is_some()) {
        assert!(start.elapsed() < Duration::from_secs(20), "still loading");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn calls(f: &Fake) -> Vec<Call> {
    f.calls.lock().unwrap().clone()
}

#[test]
fn the_shell_alone_runs_in_the_folder_as_it_is_spelled() {
    let (t, mut app) = fixture();
    let fake = faked(&mut app);
    // (a name on Windows has no double quote)
    let quoted = if cfg!(windows) { "it's" } else { "it's \"q\"" };
    for name in ["a b", "한글", quoted, "-dash"] {
        let dir = t.path().join(name);
        fs::create_dir(&dir).unwrap();
        app.panels[0].cwd = dir.clone();
        open(&mut app);
        assert!(app.has_pending_shell(), "{name}: queued for the main loop");
        run(&mut app);
        let c = calls(&fake).pop().unwrap();
        assert_eq!(
            c.argv,
            crate::subshell::local_argv(OsStr::new("/bin/zsh"), TargetOs::current())
        );
        assert_eq!(c.cwd.as_os_str(), dir.as_os_str());
        assert!(c.env.contains(&("HDIR_SUBSHELL".into(), "1".into())));
        if cfg!(unix) {
            assert!(c.env.contains(&("PWD".into(), dir.into_os_string())));
        }
    }
}

#[test]
fn back_at_once_with_the_panels_read_again_and_no_exit_status() {
    let (t, mut app) = fixture();
    let fake = faked(&mut app);
    *fake.end.lock().unwrap() = Some(Ok(130));
    app.status = Some("old".into());
    open(&mut app);
    fs::write(t.path().join("made-in-the-shell"), "x").unwrap();
    run(&mut app);
    settle(&mut app);
    assert!(
        app.panels[0]
            .entries
            .iter()
            .any(|e| e.name == "made-in-the-shell")
    );
    assert_eq!(app.status, None);
    assert_eq!(*fake.keys_waited.lock().unwrap(), 0);
    assert!(app.fail_box.is_empty());
    let said = fake.said.lock().unwrap().clone();
    assert_eq!(said, ["hdir: exit 또는 Ctrl+D로 돌아갑니다"]);
}

#[test]
fn a_shell_that_cannot_start_is_told() {
    let (_t, mut app) = fixture();
    let fake = faked(&mut app);
    *fake.end.lock().unwrap() = Some(Err("No such file".into()));
    open(&mut app);
    run(&mut app);
    assert!(!app.fail_box.is_empty());
    let status = app.status.clone().unwrap();
    assert!(status.contains("No such file"), "{status}");
}

#[test]
fn not_in_an_archive_or_a_list_of_found_files() {
    let (_t, mut app) = fixture();
    let _fake = faked(&mut app);
    app.panels[0].location = Location::List(Arc::new(crate::feed::ListSession {
        id: 1,
        root: app.panels[0].cwd.clone(),
        query: "find".into(),
        capped: false,
        back_focus: None,
    }));
    open(&mut app);
    assert!(!app.has_pending_shell());
    assert!(app.status.is_some());
}

#[test]
fn a_question_that_waits_is_shown_instead() {
    let (tmp, mut app) = fixture_job();
    let fake = faked(&mut app);
    start_conflict(&mut app, &tmp);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none(), "put aside");
    open(&mut app);
    assert!(!app.has_pending_shell());
    assert!(app.dialog.is_some(), "the question is up");
    assert!(calls(&fake).is_empty());
}

#[cfg(unix)]
#[test]
fn a_server_panel_gets_the_servers_login_shell() {
    let (_t, mut app, _ssh) = ssh_env();
    connect_prod(&mut app);
    let fake = faked(&mut app);
    open(&mut app);
    assert!(app.has_pending_shell());
    run(&mut app);
    let t = app.panels[1].location.session().unwrap().target.clone();
    let c = calls(&fake).pop().unwrap();
    assert_eq!(
        c.argv,
        crate::remote::remote_login_shell_argv(&t, b"/srv/data")
    );
    assert_eq!(c.cwd, PathBuf::from("."));
    assert_eq!(app.status, None);
}

#[cfg(unix)]
#[test]
fn a_dead_session_is_told_before_and_after() {
    let (_t, mut app, _ssh) = ssh_env();
    connect_prod(&mut app);
    let _fake = faked(&mut app);
    app.panels[1].location.session().unwrap().set_alive(false);
    open(&mut app);
    assert!(!app.has_pending_shell());
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
}

#[test]
fn the_window_front_end_opens_a_new_terminal_instead() {
    let (t, mut app) = fixture();
    let fake = faked(&mut app);
    app.settings.terminal = Some("myterm".into());
    app.log_in_without_a_terminal();
    open(&mut app);
    assert!(!app.has_pending_shell());
    assert_eq!(fake.spawned.lock().unwrap().len(), 1);
    assert_eq!(fake.spawned.lock().unwrap()[0], app.panels[0].cwd);
    drop(t);
}

#[cfg(unix)]
#[test]
fn the_window_front_end_cannot_on_a_server_yet() {
    let (_t, mut app, _ssh) = ssh_env();
    connect_prod(&mut app);
    let fake = faked(&mut app);
    app.log_in_without_a_terminal();
    open(&mut app);
    assert!(!app.has_pending_shell());
    assert!(fake.spawned.lock().unwrap().is_empty());
    assert!(app.status.as_deref().unwrap().contains("GUI"));
}

#[test]
fn hdir_started_in_such_a_shell_says_so() {
    let (_t, mut app) = fixture();
    app.note_subshell(None);
    assert_eq!(app.status, None);
    app.note_subshell(Some("1".into()));
    assert_eq!(
        app.status.as_deref(),
        Some("hdir 안에서 연 셸입니다. exit로 돌아갑니다")
    );
    app.status = Some("a warning".into());
    app.note_subshell(Some("1".into()));
    assert_eq!(
        app.status.as_deref(),
        Some("a warning · hdir 안에서 연 셸입니다. exit로 돌아갑니다")
    );
    assert!(app.running);
}

#[test]
fn the_leader_the_menu_and_the_palette_have_it() {
    let (_t, mut app) = fixture();
    let _fake = faked(&mut app);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('!'));
    assert!(app.has_pending_shell(), "leader");
    let (_t, mut app) = fixture();
    app.open_main_menu();
    pick(&mut app, "셸 열기");
    assert!(app.has_pending_shell(), "F9 menu");
    assert!(crate::palette::ORDER.contains(&Action::Subshell));
    assert_eq!(Action::from_name("subshell"), Some(Action::Subshell));
}

/// 255 is ssh's own failure, or the shell's last command: the master says
/// which. Without one (Windows) nothing is asked on the UI thread.
#[cfg(unix)]
#[test]
fn exit_255_is_a_lost_connection_only_when_the_master_is_gone() {
    for (up, shared, lost) in [
        (true, true, false),
        (false, true, true),
        (false, false, false),
    ] {
        let (_t, mut app, ssh) = ssh_env();
        connect_prod(&mut app);
        let fake = faked(&mut app);
        *fake.end.lock().unwrap() = Some(Ok(255));
        if !shared {
            let s = app.panels[1].location.session().unwrap();
            let target = s.target.without_sharing();
            let alone = Arc::new(RemoteSession::new(
                s.name.clone(),
                target,
                s.os.clone(),
                s.scp_mode,
                ssh.clone(),
            ));
            app.panels[1].location = Location::Remote(alone);
        }
        // a login made only to check would say no
        script(&ssh, |a| {
            crate::testutil::remote_cmd(a)
                .filter(|c| *c == "exit 0")
                .map(|_| out(255, ""))
        });
        ssh.master_up.store(up, std::sync::atomic::Ordering::SeqCst);
        open(&mut app);
        run(&mut app);
        assert_eq!(
            app.status.as_deref() == Some(disconnected_msg()),
            lost,
            "master up: {up}, shared: {shared}"
        );
    }
}

#[test]
fn a_local_folder_that_is_gone_is_told_as_such() {
    let (t, mut app) = fixture();
    let fake = faked(&mut app);
    *fake.end.lock().unwrap() = Some(Err("No such file".into()));
    app.panels[0].cwd = t.path().join("지워진 it's");
    open(&mut app);
    run(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.starts_with("폴더가 없음: "), "{status}");
    assert!(status.contains("지워진 it's"), "{status}");
    assert!(app.fail_box.is_empty());
}

#[test]
fn what_was_typed_is_thrown_away_before_the_shell_and_after_it() {
    let (_t, mut app) = fixture();
    let fake = faked(&mut app);
    let log = Arc::new(Mutex::new(Vec::new()));
    let (seen, ran) = (Arc::clone(&log), Arc::clone(&fake));
    app.discard_input = Arc::new(move || seen.lock().unwrap().push(calls(&ran).len()));
    open(&mut app);
    assert!(app.has_pending_subshell());
    run(&mut app);
    assert_eq!(*log.lock().unwrap(), [0, 1]);
}

#[test]
fn not_inside_an_archive() {
    let (_t, mut app) = fixture();
    let _fake = faked(&mut app);
    super::archive_app::make_zip(&app.panels[0].cwd.join("a.zip"));
    app.panels[0].reload();
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.active_panel().location.is_archive());
    app.status = None;
    open(&mut app);
    assert!(!app.has_pending_shell());
    assert_eq!(app.status, Some(archive_unsupported()));
}

#[test]
fn not_in_the_trash_view() {
    let (_t, mut app) = fixture();
    let _fake = faked(&mut app);
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    for in_trash in [false, true] {
        app.status = None;
        if in_trash {
            // bound by the person in the trash's keys or leader menu
            app.trash_action(Action::Subshell, false);
        } else {
            open(&mut app);
        }
        assert!(!app.has_pending_shell());
        assert_eq!(
            app.status.as_deref(),
            Some("휴지통에서는 셸을 열 수 없음"),
            "{in_trash}"
        );
    }
}

// ---- HDIR-359: what lies over the panels keeps the keys

/// The shell has no key of its own: one the person bound.
fn bind_shell(app: &mut App) {
    let cfg: crate::keymap::KeysConfig = toml::from_str("[bind]\nsubshell = \"Ctrl+F9\"").unwrap();
    app.settings.keymap = crate::keymap::build(&cfg).0;
}

fn press_bound(app: &mut App) {
    press_mods(app, KeyCode::F(9), KeyModifiers::CONTROL);
}

fn press_leader(app: &mut App) {
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('!'));
}

#[test]
fn the_bound_key_and_the_leader_open_it_from_the_panels() {
    for keys in [press_bound, press_leader] {
        let (_t, mut app) = fixture();
        let _fake = faked(&mut app);
        bind_shell(&mut app);
        keys(&mut app);
        assert!(app.pending_shell.is_some());
    }
}

#[test]
fn a_dialog_keeps_the_keys_of_the_shell() {
    // a text field, and a question
    for open_with in [KeyCode::F(7), KeyCode::F(8)] {
        let (_t, mut app) = fixture();
        let fake = faked(&mut app);
        bind_shell(&mut app);
        cursor_to(&mut app, "f.txt");
        press(&mut app, open_with);
        assert!(app.dialog.is_some(), "{open_with:?}");
        press_bound(&mut app);
        press_leader(&mut app);
        assert!(app.dialog.is_some(), "{open_with:?}");
        assert!(app.pending_shell.is_none(), "{open_with:?}");
        assert!(calls(&fake).is_empty());
    }
}

#[test]
fn the_command_palette_keeps_the_keys_of_the_shell() {
    let (_t, mut app) = fixture();
    let fake = faked(&mut app);
    bind_shell(&mut app);
    press_mods(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    assert!(app.palette.is_some());
    press_bound(&mut app);
    press_leader(&mut app);
    assert!(app.palette.is_some(), "typed into its query");
    assert!(app.pending_shell.is_none());
    assert!(calls(&fake).is_empty());
}
