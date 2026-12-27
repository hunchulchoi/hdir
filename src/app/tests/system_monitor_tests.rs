use super::*;
use crate::launcher::Launcher;
use crate::sysmon::Env;
use std::sync::Mutex;

struct Fake {
    log: Mutex<Vec<String>>,
    result: Mutex<Result<i32, String>>,
}

impl Launcher for Fake {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("the monitor uses run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("the monitor owns the terminal")
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("wait_key".into());
    }
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        let a: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        self.log
            .lock()
            .unwrap()
            .push(format!("shell {} @{}", a.join("|"), cwd.display()));
        self.result.lock().unwrap().clone()
    }
    fn wait_key_after(&self, _: i32) {
        self.log.lock().unwrap().push("wait_key".into());
    }
}

/// An app whose machine has only `have` installed.
fn setup(have: &'static [&'static str], windows: bool, cfg: &str) -> (TempDir, App, Arc<Fake>) {
    let (t, mut app) = configured(cfg, Some("truecolor"));
    let fake = Arc::new(Fake {
        log: Mutex::new(Vec::new()),
        result: Mutex::new(Ok(0)),
    });
    app.launcher = fake.clone();
    app.monitor_env = Env {
        windows,
        have: Arc::new(move |p| have.contains(&p)),
    };
    (t, app, fake)
}

fn run(app: &mut App, f: &Arc<Fake>) -> Vec<String> {
    let f2 = Arc::clone(f);
    app.run_monitor(move |go| {
        f2.log.lock().unwrap().push("suspend".into());
        let r = go();
        f2.log.lock().unwrap().push("resume".into());
        Ok(r)
    });
    f.log.lock().unwrap().clone()
}

fn remote(app: &mut App, cwd: &str) -> Arc<RemoteSession> {
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess.clone());
    app.panels[0].cwd = PathBuf::from(cwd);
    sess
}

#[test]
fn local_suspends_and_runs_the_first_monitor_found_in_the_panel_cwd() {
    let (_t, mut app, f) = setup(&["htop", "top"], false, "");
    let cwd = app.panels[0].cwd.clone();
    assert!(!app.has_pending_monitor());
    app.panel_action(Action::SystemMonitor);
    assert!(app.has_pending_monitor(), "queued for the main loop");
    assert!(
        f.log.lock().unwrap().is_empty(),
        "nothing runs before the suspend"
    );
    let log = run(&mut app, &f);
    // no "press a key" after it: the monitor ends with its own quit key
    assert_eq!(
        log,
        vec![
            "suspend".to_string(),
            format!("shell htop @{}", cwd.display()),
            "resume".to_string()
        ]
    );
    assert!(!app.has_pending_monitor());
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("htop")),
        "{:?}",
        app.status
    );
}

#[test]
fn without_any_monitor_it_says_so_and_runs_nothing() {
    let (_t, mut app, f) = setup(&[], false, "");
    app.panel_action(Action::SystemMonitor);
    assert!(!app.has_pending_monitor());
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("btop")),
        "{:?}",
        app.status
    );
    assert!(f.log.lock().unwrap().is_empty());
}

#[test]
fn the_config_command_comes_first_and_keeps_its_arguments() {
    let (_t, mut app, f) = setup(
        &["btop", "glances"],
        false,
        "[monitor]\ncommand = [\"glances -t 2\", \"btop\"]\n",
    );
    let cwd = app.panels[0].cwd.clone();
    app.panel_action(Action::SystemMonitor);
    let log = run(&mut app, &f);
    assert_eq!(log[1], format!("shell glances|-t|2 @{}", cwd.display()));
}

#[test]
fn a_failing_monitor_reports_the_exit_code_or_the_error() {
    let (_t, mut app, f) = setup(&["btop"], false, "");
    *f.result.lock().unwrap() = Ok(3);
    app.panel_action(Action::SystemMonitor);
    run(&mut app, &f);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains('3')),
        "{:?}",
        app.status
    );
    *f.result.lock().unwrap() = Err("boom".into());
    app.panel_action(Action::SystemMonitor);
    run(&mut app, &f);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("boom")),
        "{:?}",
        app.status
    );
}

#[test]
fn windows_without_btop_opens_the_builtin_monitor_pane_with_a_note() {
    let (_t, mut app, f) = setup(&["htop", "top"], true, "");
    assert!(app.monitor.is_none());
    app.panel_action(Action::SystemMonitor);
    assert!(!app.has_pending_monitor());
    assert!(app.monitor.is_some(), "the HDIR-187 pane");
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("btop")),
        "{:?}",
        app.status
    );
    assert!(f.log.lock().unwrap().is_empty());
}

#[test]
fn windows_with_a_missing_configured_command_names_that_command() {
    let (_t, mut app, _f) = setup(&[], true, "[monitor]\ncommand = \"glances\"\n");
    app.panel_action(Action::SystemMonitor);
    assert!(app.monitor.is_some());
    let s = app.status.clone().unwrap();
    assert!(s.contains("glances") && !s.contains("btop"), "{s}");
}

#[test]
fn a_failed_run_waits_for_a_key_so_its_message_can_be_read() {
    let (_t, mut app, f) = setup(&["btop"], false, "");
    *f.result.lock().unwrap() = Ok(255);
    app.panel_action(Action::SystemMonitor);
    let log = run(&mut app, &f);
    assert_eq!(log[2], "wait_key", "{log:?}");
    assert_eq!(log[3], "resume", "the key is read inside the suspend");
    f.log.lock().unwrap().clear();
    *f.result.lock().unwrap() = Err("no such program".into());
    app.panel_action(Action::SystemMonitor);
    let log = run(&mut app, &f);
    assert!(log.contains(&"wait_key".to_string()), "{log:?}");
    // a clean exit goes straight back
    f.log.lock().unwrap().clear();
    *f.result.lock().unwrap() = Ok(0);
    app.panel_action(Action::SystemMonitor);
    let log = run(&mut app, &f);
    assert!(!log.contains(&"wait_key".to_string()), "{log:?}");
}

#[test]
fn windows_with_btop_runs_it() {
    let (_t, mut app, f) = setup(&["btop"], true, "");
    app.panel_action(Action::SystemMonitor);
    assert!(app.has_pending_monitor() && app.monitor.is_none());
    assert!(run(&mut app, &f)[1].starts_with("shell btop @"));
}

#[test]
fn a_server_panel_runs_the_chain_there_over_the_master_with_a_tty() {
    // the local machine has no btop: it is the server that is looked at
    let (_t, mut app, f) = setup(&[], false, "");
    remote(&mut app, "/srv/it's d");
    app.panel_action(Action::SystemMonitor);
    assert!(app.has_pending_monitor());
    let log = run(&mut app, &f);
    // written out, not built by the code under test; the folder being
    // gone must not stop the monitor (`;`, not `&&`)
    let want = "shell ssh|-o|ControlPath=/tmp/hdir-1/cm-%C|-o|ConnectTimeout=10|\
        -o|ServerAliveInterval=15|-o|ServerAliveCountMax=2|-t|--|prod-web|\
        cd -- '/srv/it'\\''s d' 2>/dev/null; {\n\
        command -v 'btop' >/dev/null 2>&1 && exec 'btop' || \
        command -v 'htop' >/dev/null 2>&1 && exec 'htop' || exec 'top'\n} @.";
    assert_eq!(crate::testutil::unwrap_login(&log[1]), want);
}

#[test]
fn a_server_panel_uses_remote_command_and_a_local_command_does_not_leak() {
    let (_t, mut app, f) = setup(
        &["glances"],
        false,
        "[monitor]\ncommand = \"glances\"\nremote_command = [\"htop -d 5\"]\n",
    );
    remote(&mut app, "/srv");
    app.panel_action(Action::SystemMonitor);
    let log = run(&mut app, &f);
    let log: Vec<String> = log
        .iter()
        .map(|l| crate::testutil::unwrap_login(l))
        .collect();
    assert!(log[1].contains("exec 'htop' '-d' '5'"), "{}", log[1]);
    assert!(!log[1].contains("glances"), "{}", log[1]);
}

#[test]
fn a_disconnected_server_panel_is_refused() {
    let (_t, mut app, f) = setup(&["btop"], false, "");
    let sess = remote(&mut app, "/srv");
    sess.set_alive(false);
    app.panel_action(Action::SystemMonitor);
    assert!(!app.has_pending_monitor());
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
    assert!(f.log.lock().unwrap().is_empty());
}

#[test]
fn the_trash_view_refuses() {
    let (_t, mut app, _f) = setup(&["btop"], false, "");
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    app.panel_action(Action::SystemMonitor);
    assert!(!app.has_pending_monitor());
    assert_eq!(
        app.status.as_deref(),
        Some("휴지통에서는 시스템 모니터를 열 수 없음")
    );
}

#[test]
fn an_archive_refuses_through_the_archive_block() {
    assert!(matches!(
        archive_block(Action::SystemMonitor, true, false),
        Some(ArchiveBlock::Unsupported)
    ));
    assert!(archive_block(Action::SystemMonitor, false, true).is_none());
}

#[test]
fn a_front_end_that_cannot_suspend_has_a_box_for_it() {
    let (_t, mut app, _f) = setup(&["btop"], false, "");
    let shown = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&shown);
    app.shell_start = Arc::new(move |start| {
        kept.lock().unwrap().push(start.argv);
        Err("no".into())
    });
    app.panel_action(Action::SystemMonitor);
    assert!(app.work_in_a_box());
    super::shell_tests::until(&mut app, |a| !a.box_is_open());
    assert!(!app.has_pending_monitor());
    assert_eq!(*shown.lock().unwrap(), [["btop"]]);
}
