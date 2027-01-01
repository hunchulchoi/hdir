//! HDIR-35/37/43/44: ssh panels

use super::*;
use crate::config::Mode;
use crate::remote::{check_argv, master_argv};
use crate::servers::ServerConfig;
use crate::session::{CmdOutput, disconnected_msg};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct FakeSsh {
    pub(super) master_up: AtomicBool,
    pub(super) auth_ok: AtomicBool,
    down: AtomicBool,
    pub(super) interactive: Mutex<Vec<Vec<String>>>,
    checks: Mutex<usize>,
    /// Held by a test to make every remote listing hang.
    list_gate: Mutex<()>,
    tree: HashMap<&'static str, Vec<(&'static str, &'static str)>>,
    /// Every ssh/scp argv that is not a master check or `ssh -V`.
    pub(super) calls: Mutex<Vec<Vec<String>>>,
    /// Tests script answers here; `None` falls through to the defaults.
    hook: Mutex<Option<Hook>>,
    /// What `printf "$HOME"` answers.
    home: Mutex<String>,
    /// What `ssh -G` names as the socket of a master.
    socket: Mutex<Option<PathBuf>>,
    /// Tests give a delete that does not end here.
    hangs: Mutex<Option<Arc<crate::testutil::FakeStreamCmd>>>,
    /// The times `ssh -G` was run.
    asked: Mutex<usize>,
}

type Hook = Box<dyn Fn(&[String]) -> Option<CmdOutput> + Send + Sync>;

impl FakeSsh {
    fn new(master_up: bool) -> Arc<Self> {
        let mut tree = HashMap::new();
        tree.insert(
            "/srv/data",
            vec![("d", "sub"), ("f", "a.txt"), ("f", "한글 b.txt")],
        );
        tree.insert("/srv/data/sub", vec![("f", "deep.txt")]);
        tree.insert("/home/choi", vec![("d", "work")]);
        Arc::new(Self {
            master_up: AtomicBool::new(master_up),
            auth_ok: AtomicBool::new(true),
            down: AtomicBool::new(false),
            interactive: Mutex::new(Vec::new()),
            checks: Mutex::new(0),
            list_gate: Mutex::new(()),
            tree,
            calls: Mutex::new(Vec::new()),
            hook: Mutex::new(None),
            home: Mutex::new("/home/choi".into()),
            socket: Mutex::new(None),
            asked: Mutex::new(0),
            hangs: Mutex::new(None),
        })
    }
}

pub(super) fn out(code: i32, stdout: &str) -> CmdOutput {
    CmdOutput {
        code: Some(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

use crate::testutil::strs;

impl Cmd for FakeSsh {
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        let a = strs(argv);
        if a == ["ssh", "-V"] {
            return CmdOutput {
                code: Some(0),
                stdout: Vec::new(),
                stderr: b"OpenSSH_9.6p1\n".to_vec(),
            };
        }
        if a.iter().any(|x| x == "-O") {
            *self.checks.lock().unwrap() += 1;
            return out(
                if self.master_up.load(Ordering::SeqCst) {
                    0
                } else {
                    255
                },
                "",
            );
        }
        if a.iter().any(|x| x == "-G") {
            *self.asked.lock().unwrap() += 1;
            let sock = self.socket.lock().unwrap().clone();
            let line = sock.map(|s| format!("controlpath {}\n", s.display()));
            return out(0, &line.unwrap_or_default());
        }
        if self.down.load(Ordering::SeqCst) {
            return out(255, "");
        }
        let i = a.iter().position(|s| s == "--").unwrap();
        let cmd = a.get(i + 2).map_or("", String::as_str);
        if cmd != "uname -s" {
            self.calls.lock().unwrap().push(a.clone());
        }
        if let Some(h) = self.hook.lock().unwrap().as_ref()
            && let Some(o) = h(&a)
        {
            // a login without a terminal that worked made a master
            if o.code == Some(0) && a.iter().any(|x| x == "-fN") {
                self.master_up.store(true, Ordering::SeqCst);
            }
            return o;
        }
        if a.iter().any(|x| x == "-fN") {
            self.master_up.store(true, Ordering::SeqCst);
            return out(0, "");
        }
        if a[0] == "scp" || a[0] == "pipe" {
            return out(0, "");
        }
        if let Some(o) = crate::testutil::fake_dirs(cmd) {
            return o;
        }
        if cmd == "uname -s" {
            return out(0, "Linux\n");
        }
        if cmd.contains("\"$HOME\"") && !cmd.starts_with("cd -- ") {
            return out(0, &format!("{}\0", self.home.lock().unwrap()));
        }
        if !cmd.starts_with("cd -- ") {
            return out(0, ""); // mkdir, mv, rm, ... succeed by default
        }
        let dir = cmd
            .strip_prefix("cd -- ")
            .map(|r| r.split(" && ").next().unwrap().trim_matches('\''))
            .unwrap();
        if cmd.contains("$PWD") {
            let dir = if dir == "." || dir == "\"$HOME\"" {
                "/home/choi"
            } else {
                dir
            };
            return out(0, &format!("{dir}\0"));
        }
        drop(self.list_gate.lock().unwrap()); // tests hold it to hang listings
        match self.tree.get(dir) {
            Some(items) => {
                let recs: String = items
                    .iter()
                    .map(|(k, n)| format!("{k}\t5\t1700000000.0\t644\t\t{n}\0"))
                    .collect();
                out(0, &recs)
            }
            None => CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: b"cd: no such directory\n".to_vec(),
            },
        }
    }
    /// Only the settings of hdir on the server and a delete come as a stream
    /// here; `hangs`: the delete ends when it is killed.
    fn spawn_stream(&self, argv: &[OsString]) -> Result<crate::session::Stream, String> {
        let cmd = strs(argv).concat();
        let cmd = crate::testutil::remote_cmd(&strs(argv)).map_or(cmd, str::to_string);
        let delete = cmd.contains("rm -rf --");
        if delete && let Some(hangs) = self.hangs.lock().unwrap().as_ref() {
            self.calls.lock().unwrap().push(strs(argv));
            return hangs.spawn_stream(argv);
        }
        ((delete || cmd.contains("visits.toml"))
            .then(|| crate::testutil::ended_stream(self.run(argv))))
        .ok_or_else(|| "no stream".into())
    }
    /// Answered as one `["pipe", from.., "|", to..]` argv (see
    /// `testutil::FakeCmd::run_pipe`).
    fn run_pipe(
        &self,
        from: &[OsString],
        to: &[OsString],
        _cancel: &AtomicBool,
    ) -> (CmdOutput, CmdOutput) {
        let mut all = vec![OsString::from("pipe")];
        all.extend(from.iter().cloned());
        all.push(OsString::from("|"));
        all.extend(to.iter().cloned());
        (out(0, ""), self.run(&all))
    }
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        self.interactive.lock().unwrap().push(strs(argv));
        if self.auth_ok.load(Ordering::SeqCst) {
            self.master_up.store(true, Ordering::SeqCst);
            out(0, "")
        } else {
            out(255, "")
        }
    }
}

/// Remote shell commands other than listings and path lookups.
fn cmds(f: &FakeSsh) -> Vec<String> {
    f.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|a| crate::testutil::remote_cmd(a).map(str::to_string))
        .filter(|c| !c.starts_with("cd -- "))
        .collect()
}

impl FakeSsh {
    /// Every command that was sent.
    pub(super) fn sent(&self) -> Vec<String> {
        all_cmds(self)
    }
}

/// Every remote shell command, listings included.
fn all_cmds(f: &FakeSsh) -> Vec<String> {
    f.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|a| crate::testutil::remote_cmd(a).map(str::to_string))
        .collect()
}

pub(super) fn script(
    f: &FakeSsh,
    h: impl Fn(&[String]) -> Option<CmdOutput> + Send + Sync + 'static,
) {
    *f.hook.lock().unwrap() = Some(Box::new(h));
}

pub(super) fn env_with(master_up: bool) -> (TempDir, App, Arc<FakeSsh>) {
    let (t, mut app) = fixture();
    let fake = FakeSsh::new(master_up);
    app.cmd = fake.clone();
    app.control_path = t.path().join("cm/cm-%C");
    app.ssh_hosts = vec![SshHost {
        alias: "web".into(),
        hostname: Some("web.example.com".into()),
        user: Some("choi".into()),
        port: None,
        source: PathBuf::new(),
        line: 0,
    }];
    app.settings.config.servers = vec![ServerConfig {
        name: Some("prod".into()),
        host: Some("prod-web".into()),
        path: Some("/srv/data".into()),
        theme: Some("mdir-red".into()),
        ..ServerConfig::default()
    }];
    (t, app, fake)
}

pub(super) fn env() -> (TempDir, App, Arc<FakeSsh>) {
    env_with(true)
}

/// A front end without a terminal (the window) connecting to "prod",
/// where ssh's login ends with `code` and `stderr`.
fn connect_without_a_terminal(code: i32, stderr: &str) -> (TempDir, App, Arc<FakeSsh>) {
    let (t, mut app, f) = env_with(false);
    let stderr = stderr.as_bytes().to_vec();
    script(&f, move |a| {
        a.iter().any(|x| x == "-fN").then(|| CmdOutput {
            code: Some(code),
            stdout: Vec::new(),
            stderr: stderr.clone(),
        })
    });
    app.log_in_without_a_terminal();
    app.connect_by_name(0, "prod", None);
    wait_remote(&mut app);
    app.tick();
    (t, app, f)
}

#[test]
fn without_a_terminal_ssh_logs_in_with_keys_only() {
    let (_t, app, f) = connect_without_a_terminal(0, "");
    assert!(app.panels[0].location.is_remote(), "{:?}", app.status);
    assert!(!app.has_pending_master());
    assert!(f.interactive.lock().unwrap().is_empty());
    let calls = f.calls.lock().unwrap();
    let logins: Vec<_> = calls
        .iter()
        .filter(|a| a.iter().any(|x| x == "-fN"))
        .collect();
    assert_eq!(logins.len(), 1, "{logins:?}");
    assert_eq!(
        crate::testutil::without_log(logins[0])[..3],
        ["ssh", "-o", "BatchMode=yes"]
    );
}

const WANTS_PASSWORD: &str = "Warning: x\nchoi@prod-web: Permission denied (publickey,password).\n";

/// The window asks for the password in its box, and connects.
#[cfg(unix)]
#[test]
fn a_login_that_needs_a_password_is_asked_in_the_box() {
    use super::shell_tests::{Fake, Seen, until};
    for (code, works) in [(0, true), (255, false)] {
        let (_t, mut app, f) = connect_without_a_terminal(255, WANTS_PASSWORD);
        assert!(app.has_pending_master() && app.is_connecting());
        let started = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&started);
        app.shell_start = Arc::new(move |s| {
            let seen = Seen::on(s.screen.clone().unwrap());
            kept.lock()
                .unwrap()
                .push((strs(&s.argv), Arc::clone(&seen)));
            Ok(Box::new(Fake(seen)))
        });
        assert!(app.work_in_a_box());
        until(&mut app, |a| a.box_takes_text());
        let (argv, seen) = started.lock().unwrap().remove(0);
        seen.says("choi@prod-web's password: ");
        app.tick();
        let shot = draw_text(&mut app, 100, 24);
        assert!(shot.contains("연결을 확인"), "{shot}");
        assert!(shot.contains("choi@prod-web's password:"), "{shot}");
        assert!(shot.lines().last().unwrap().contains("prod"), "{shot}");
        for c in "s3cret".chars().map(KeyCode::Char).chain([KeyCode::Enter]) {
            app.handle_event(Event::Key(key(c, KeyEventKind::Press)));
        }
        assert_eq!(seen.take_sent(), "s3cret\r");
        let ssh = argv.iter().position(|a| a == "ssh").unwrap();
        assert!(argv[ssh..].contains(&"-fN".to_string()), "{argv:?}");
        assert!(!argv.contains(&"BatchMode=yes".to_string()), "{argv:?}");
        f.master_up.store(works, Ordering::SeqCst);
        seen.exits(code);
        until(&mut app, |a| !a.box_is_open());
        wait_remote(&mut app);
        assert_eq!(app.panels[0].location.is_remote(), works);
        assert!(!app.is_connecting() && !app.has_pending_master());
        assert!(f.interactive.lock().unwrap().is_empty());
        let said = app.status.clone().unwrap_or_default();
        assert_eq!(said.contains("연결 실패"), !works, "{said}");
    }
}

/// The close button at the password prompt gives the login up.
#[cfg(unix)]
#[test]
fn a_login_ended_in_the_box_is_a_cancelled_one() {
    use super::shell_tests::{Fake, Seen, until};
    let (_t, mut app, _f) = connect_without_a_terminal(255, WANTS_PASSWORD);
    app.shell_start = Arc::new(move |s| Ok(Box::new(Fake(Seen::on(s.screen.clone().unwrap())))));
    assert!(app.work_in_a_box());
    until(&mut app, |a| a.box_takes_text());
    app.request_quit();
    app.request_quit();
    until(&mut app, |a| !a.box_is_open());
    assert!(app.running && !app.is_connecting());
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("취소"), "{said}");
}

/// A password is of no use without a connection to share it.
#[test]
fn a_password_that_every_command_would_ask_for_is_not_asked_for() {
    let (_t, mut app, f) = env_with(false);
    script(&f, move |a| {
        a.iter().any(|x| x == "BatchMode=yes").then(|| CmdOutput {
            code: Some(255),
            stderr: WANTS_PASSWORD.into(),
            ..CmdOutput::default()
        })
    });
    // as on Windows
    app.control_path = PathBuf::new();
    app.log_in_without_a_terminal();
    app.connect_by_name(0, "prod", None);
    wait_remote(&mut app);
    assert!(!app.is_connecting() && !app.has_pending_master());
    assert!(!app.panels[0].location.is_remote());
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("키 인증"), "{said}");
}

fn alt(app: &mut App, f: u8) {
    press_mods(app, KeyCode::F(f), KeyModifiers::ALT);
}

/// Tick until connecting and loading are over, or auth is needed.
pub(super) fn wait_remote(app: &mut App) {
    let start = Instant::now();
    while (app.is_connecting() || app.panels.iter().any(|p| p.loading.is_some()))
        && !app.has_pending_master()
    {
        assert!(start.elapsed() < Duration::from_secs(30), "remote timeout");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

pub(super) fn run_master_ok(app: &mut App) {
    app.run_master(|f| Ok(f()));
}

/// Connect the right panel to "prod" (picker item 1) and make it active.
pub(super) fn connect_prod(app: &mut App) {
    alt(app, 2);
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    wait_remote(app);
}

fn names(app: &App, i: usize) -> Vec<String> {
    app.panels[i]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

pub(super) fn submit(app: &mut App, cmd: &str) {
    press(app, KeyCode::Char(':'));
    type_str(app, cmd);
    press(app, KeyCode::Enter);
}

#[test]
fn a_server_reached_and_left_again_drops_a_waiting_cd() {
    let (t, mut app, _f) = env();
    let root = app.panels[0].cwd.clone();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    app.cd_wait = Duration::ZERO;
    app.cd_lookup = Arc::new(move |cwd, p| {
        let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(60));
        crate::cmdline::reach(cwd, p)
    });
    submit(&mut app, "cd adir");
    assert!(app.cd_waiting());
    // (no key from here on)
    app.connect_by_name(0, "prod", None);
    wait_remote(&mut app);
    assert!(app.panels[0].location.is_remote());
    assert!(!app.cd_waiting());
    app.switch_local(0);
    release.send(()).unwrap();
    let start = Instant::now();
    while app.cd_running() > 0 {
        assert!(start.elapsed() < Duration::from_secs(30), "no end");
        std::thread::sleep(Duration::from_millis(2));
    }
    wait_remote(&mut app);
    assert_eq!(app.panels[0].cwd, root);
    drop(t);
}

#[test]
fn following_a_log_on_a_remote_panel_opens_a_pane_on_that_server() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    cursor_to(&mut app, "a.txt");
    press_mods(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    let pane = app.follow.as_ref().expect("a pane opened");
    let sess = app.active_panel().location.session().unwrap();
    assert!(pane.session.as_ref().is_some_and(|s| Arc::ptr_eq(s, sess)));
}

#[test]
fn disk_usage_on_a_remote_panel_opens_the_pane_on_that_server() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('b'), KeyModifiers::ALT);
    let pane = app.du.as_ref().expect("a pane opened");
    let sess = app.active_panel().location.session().unwrap();
    assert!(pane.session().is_some_and(|s| Arc::ptr_eq(s, sess)));
    assert_eq!(pane.root, app.active_panel().cwd);
    assert_eq!(app.status, None);
}

#[test]
fn ctrl_p_on_a_remote_panel_says_it_is_not_available_yet() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.jump.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("원격 패널에서는 파일 점프를 아직 지원하지 않음")
    );
}

#[test]
fn ctrl_r_on_a_remote_panel_says_it_is_not_supported_yet() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert!(app.rename.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("원격 패널에서는 아직 지원하지 않음")
    );
}

#[test]
fn ctrl_k_with_a_remote_panel_says_it_is_not_supported_yet() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
    assert!(app.compare.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("원격 패널에서는 아직 지원하지 않음")
    );
    // the other panel remote while a local file is under the cursor
    app.status = None;
    press(&mut app, KeyCode::Tab);
    assert!(!app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
    assert!(app.compare.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("원격 패널에서는 아직 지원하지 않음")
    );
}

#[test]
fn ctrl_y_with_a_remote_panel_says_it_is_not_supported_yet() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert!(app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    assert!(app.dircmp.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("원격 패널에서는 아직 지원하지 않음")
    );
    // the other panel remote
    app.status = None;
    press(&mut app, KeyCode::Tab);
    assert!(!app.active_panel().location.is_remote());
    press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    assert!(app.dircmp.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("원격 패널에서는 아직 지원하지 않음")
    );
}

#[test]
fn alt_f1_opens_picker_with_local_and_servers() {
    let (_t, mut app, _f) = env();
    alt(&mut app, 1);
    let items = app.menu.as_ref().expect("picker").menu.items.clone();
    assert_eq!(items[0], "로컬");
    assert!(
        items[1].contains("prod") && items[1].contains("prod-web"),
        "{items:?}"
    );
    assert!(
        items[2].contains("web") && items[2].contains("web.example.com"),
        "{items:?}"
    );
    assert_eq!(items.len(), 3);
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none());
}

#[test]
fn picking_a_server_connects_lists_and_activates_that_panel() {
    let (_t, mut app, f) = env();
    alt(&mut app, 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.is_connecting());
    wait_remote(&mut app);
    assert!(app.panels[1].location.is_remote());
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
    assert_eq!(names(&app, 1), vec!["..", "sub", "a.txt", "한글 b.txt"]);
    assert_eq!(app.active, 1);
    assert!(!app.panels[0].location.is_remote());
    assert!(f.interactive.lock().unwrap().is_empty(), "master was alive");
    assert!(*f.checks.lock().unwrap() >= 1);
}

#[test]
fn server_without_start_path_opens_the_remote_home() {
    let (_t, mut app, _f) = env();
    alt(&mut app, 1);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // web
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert_eq!(app.panels[0].cwd, PathBuf::from("/home/choi"));
    assert_eq!(names(&app, 0), vec!["..", "work"]);
}

#[test]
fn dead_master_runs_ssh_interactively_then_connects() {
    let (_t, mut app, f) = env_with(false);
    alt(&mut app, 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert!(app.has_pending_master());
    assert!(!app.panels[1].location.is_remote());
    run_master_ok(&mut app);
    assert!(!app.has_pending_master());
    wait_remote(&mut app);
    let t = SshTarget {
        host: "prod-web".into(),
        port: None,
        control_path: app.control_path.clone(),
    };
    let ran = crate::testutil::without_log(&f.interactive.lock().unwrap()[0]);
    assert_eq!(ran, strs(&master_argv(&t)));
    assert_eq!(strs(&check_argv(&t))[..3], ["ssh", "-O", "check"]);
    // the worker asked for the socket, the terminal did not again
    assert_eq!(*f.asked.lock().unwrap(), usize::from(cfg!(unix)));
    assert!(app.panels[1].location.is_remote());
    assert_eq!(names(&app, 1)[1], "sub");
}

/// Enter on a lost panel, with the socket of the killed master still
/// there: it is removed and a master is started again.
#[test]
fn a_reconnect_removes_the_dead_socket_of_the_killed_master() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let (_t, mut app, f) = env();
    // (a unix socket's path is short)
    let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    app.control_path = dir.path().join("cm-%C");
    let sock = dir.path().join("cm-0a");
    *f.socket.lock().unwrap() = Some(sock.clone());
    connect_prod(&mut app);
    f.down.store(true, Ordering::SeqCst);
    app.reload_panel(1, None);
    wait_remote(&mut app);
    f.down.store(false, Ordering::SeqCst);
    f.master_up.store(false, Ordering::SeqCst);
    loop {
        drop(UnixListener::bind(&sock).unwrap());
        if UnixStream::connect(&sock).is_err() {
            break;
        }
        std::fs::remove_file(&sock).unwrap();
    }
    let before = f.interactive.lock().unwrap().len();
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert!(app.has_pending_master(), "{:?}", app.status);
    run_master_ok(&mut app);
    wait_remote(&mut app);
    assert!(!sock.exists());
    assert_eq!(f.interactive.lock().unwrap().len(), before + 1);
    assert!(app.panels[1].error.is_none(), "{:?}", app.panels[1].error);
}

#[test]
fn a_login_on_the_terminal_waits_for_another_hdir_off_the_ui_thread() {
    let (_t, mut app, f) = env_with(false);
    let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    app.control_path = dir.path().join("cm-%C");
    let sock = dir.path().join("cm-0a");
    *f.socket.lock().unwrap() = Some(sock.clone());
    let go = AtomicBool::new(false);
    let other = crate::ssh_socket::lock_socket(&sock, Duration::ZERO, &go).unwrap();
    alt(&mut app, 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    crate::ssh_socket::until_waited_for(&sock);
    app.tick();
    assert!(app.is_connecting() && !app.has_pending_master());
    f.master_up.store(true, Ordering::SeqCst);
    drop(other);
    wait_remote(&mut app);
    assert!(app.panels[1].location.is_remote(), "{:?}", app.status);
    assert!(f.interactive.lock().unwrap().is_empty());
}

/// A regular file sits where the socket is to be.
#[cfg(unix)]
fn blocked_socket(app: &mut App, f: &FakeSsh) -> (TempDir, PathBuf) {
    let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    app.control_path = dir.path().join("cm-%C");
    let sock = dir.path().join("cm-0a");
    std::fs::write(&sock, "x").unwrap();
    *f.socket.lock().unwrap() = Some(sock.clone());
    (dir, sock)
}

/// Every command after the login turns sharing off, and the status
/// says so.
#[cfg(unix)]
fn assert_connected_alone(app: &App, f: &FakeSsh) {
    assert!(app.panels[1].location.is_remote(), "{:?}", app.status);
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("cm-0a") && !said.contains('\n'), "{said}");
    let calls = f.calls.lock().unwrap();
    let none = "ControlPath=none".to_string();
    assert!(calls.iter().all(|a| a.contains(&none)), "{calls:?}");
}

#[cfg(unix)]
#[test]
fn a_blocked_socket_connects_without_sharing_after_a_terminal_login() {
    let (_t, mut app, f) = env_with(false);
    let (_d, _sock) = blocked_socket(&mut app, &f);
    connect_prod(&mut app);
    assert!(app.has_pending_master(), "{:?}", app.status);
    run_master_ok(&mut app);
    wait_remote(&mut app);
    assert_eq!(f.interactive.lock().unwrap().len(), 1);
    assert_connected_alone(&app, &f);
}

#[cfg(unix)]
#[test]
fn a_blocked_socket_connects_without_sharing_without_a_terminal() {
    let (_t, mut app, f) = env_with(false);
    let (_d, _sock) = blocked_socket(&mut app, &f);
    app.log_in_without_a_terminal();
    // (with keys the check of a session that shares nothing works, too)
    connect_prod(&mut app);
    assert!(f.interactive.lock().unwrap().is_empty());
    assert_connected_alone(&app, &f);
}

/// Keys are needed then: a login that worked with a password does not
/// help the commands after it.
#[cfg(unix)]
#[test]
fn without_sharing_and_without_keys_the_failure_says_both() {
    let (_t, mut app, f) = env_with(false);
    let (_d, _sock) = blocked_socket(&mut app, &f);
    script(&f, |a| {
        a.iter().any(|x| x == "uname -s").then(|| CmdOutput {
            code: Some(255),
            stdout: Vec::new(),
            stderr: b"Permission denied (password).\n".to_vec(),
        })
    });
    connect_prod(&mut app);
    run_master_ok(&mut app);
    wait_remote(&mut app);
    assert!(!app.panels[1].location.is_remote());
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("cm-0a"), "{said}");
    assert!(said.contains("지우") || said.contains("remove"), "{said}");
    assert!(
        !said.contains("ssh on this OS") && !said.contains("이 OS"),
        "{said}"
    );
}

/// It has no socket whose folder would have to be made.
#[cfg(unix)]
#[test]
fn a_session_without_sharing_reconnects() {
    let (_t, mut app, f) = env_with(false);
    let (_d, _sock) = blocked_socket(&mut app, &f);
    app.log_in_without_a_terminal();
    connect_prod(&mut app);
    f.down.store(true, Ordering::SeqCst);
    app.reload_panel(1, None);
    wait_remote(&mut app);
    f.down.store(false, Ordering::SeqCst);
    f.master_up.store(false, Ordering::SeqCst);
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert!(app.panels[1].error.is_none(), "{:?}", app.status);
}

#[cfg(unix)]
#[test]
fn a_connect_without_a_terminal_asks_for_the_settings_once() {
    let (_t, mut app, f) = env_with(false);
    app.log_in_without_a_terminal();
    connect_prod(&mut app);
    assert!(app.panels[1].location.is_remote(), "{:?}", app.status);
    assert_eq!(*f.asked.lock().unwrap(), 1);
}

/// Given up while ssh reads its config: nothing more is run.
#[cfg(unix)]
#[test]
fn a_connect_given_up_while_the_settings_are_asked_goes_no_further() {
    let (_t, mut app, f) = env_with(false);
    // (the fake counts in `asked` when it gets `-G`)
    let held = f.asked.lock().unwrap();
    alt(&mut app, 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.switch_local(1);
    drop(held);
    let msg = app.connect_rx.recv_timeout(Duration::from_secs(30));
    assert!(matches!(msg, Ok(ConnectMsg::Done { .. })), "not given up");
    assert_eq!(*f.checks.lock().unwrap(), 0);
}

/// The session holds its socket: it is not swapped for one without.
#[cfg(unix)]
#[test]
fn a_reconnect_with_a_blocked_socket_says_to_connect_again() {
    let (_t, mut app, f) = env();
    let (_d, sock) = blocked_socket(&mut app, &f);
    std::fs::remove_file(&sock).unwrap();
    connect_prod(&mut app);
    f.down.store(true, Ordering::SeqCst);
    app.reload_panel(1, None);
    wait_remote(&mut app);
    f.down.store(false, Ordering::SeqCst);
    f.master_up.store(false, Ordering::SeqCst);
    std::fs::write(&sock, "x").unwrap();
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    // said at once: no password is asked for in vain
    assert!(!app.has_pending_master(), "{:?}", app.status);
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("cm-0a"), "{said}");
    assert!(said.contains("다시") || said.contains("again"), "{said}");
    assert!(said.contains("지우") || said.contains("Remove"), "{said}");
    assert!(f.interactive.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_reconnect_without_a_terminal_does_not_log_in_to_a_blocked_socket() {
    let (_t, mut app, f) = env();
    let (_d, sock) = blocked_socket(&mut app, &f);
    std::fs::remove_file(&sock).unwrap();
    app.log_in_without_a_terminal();
    connect_prod(&mut app);
    f.down.store(true, Ordering::SeqCst);
    app.reload_panel(1, None);
    wait_remote(&mut app);
    f.down.store(false, Ordering::SeqCst);
    f.master_up.store(false, Ordering::SeqCst);
    std::fs::write(&sock, "x").unwrap();
    f.calls.lock().unwrap().clear();
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("다시") || said.contains("again"), "{said}");
    let calls = f.calls.lock().unwrap();
    assert!(calls.is_empty(), "{calls:?}");
}

/// Something that answers there is not a master of hdir's.
#[cfg(unix)]
#[test]
fn a_blocked_socket_that_answers_is_not_shared() {
    let (_t, mut app, f) = env();
    let (_d, _sock) = blocked_socket(&mut app, &f);
    connect_prod(&mut app);
    assert!(app.has_pending_master(), "{:?}", app.status);
    run_master_ok(&mut app);
    wait_remote(&mut app);
    assert_connected_alone(&app, &f);
}

#[test]
fn a_given_up_connect_stops_its_worker_waiting() {
    let (_t, mut app, _f) = env_with(false);
    alt(&mut app, 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let cancel = Arc::clone(&app.connect_cancel[1]);
    assert!(!cancel.load(Ordering::SeqCst));
    app.switch_local(1);
    assert!(cancel.load(Ordering::SeqCst));
}

#[test]
fn two_panels_needing_auth_both_get_the_terminal_in_order() {
    let (_t, mut app, f) = env_with(false);
    alt(&mut app, 2); // right panel -> prod
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    alt(&mut app, 1); // left panel -> web
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.pending_master.len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(30), "auth requests");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    run_master_ok(&mut app);
    assert!(
        app.has_pending_master(),
        "the second request is still queued"
    );
    // the other server has no master yet
    f.master_up.store(false, Ordering::SeqCst);
    run_master_ok(&mut app);
    assert!(!app.has_pending_master());
    wait_remote(&mut app);
    let hosts: Vec<String> = f
        .interactive
        .lock()
        .unwrap()
        .iter()
        .map(|a| a[a.len() - 1].clone())
        .collect();
    assert_eq!(hosts, vec!["prod-web", "web"], "in request order");
    assert!(app.panels[0].location.is_remote());
    assert!(app.panels[1].location.is_remote());
    assert!(!app.is_connecting());
}

#[test]
fn leaving_a_hung_remote_listing_does_not_block_the_local_one() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let gate = f.list_gate.lock().unwrap();
    app.reload_panel(1, None); // hangs on the gate
    std::thread::sleep(Duration::from_millis(50));
    submit(&mut app, "local");
    let start = Instant::now();
    while app.panels[1].loading.is_some() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "local listing stuck behind the hung remote one"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!app.panels[1].location.is_remote());
    assert!(!app.panels[1].entries.is_empty());
    drop(gate);
    std::thread::sleep(Duration::from_millis(100));
    app.tick();
    assert!(!app.panels[1].location.is_remote(), "old result is dropped");
    assert!(app.panels[1].error.is_none());
}

#[test]
fn failed_auth_reports_and_keeps_the_panel_local() {
    let (_t, mut app, f) = env_with(false);
    f.auth_ok.store(false, Ordering::SeqCst);
    let before = app.panels[1].cwd.clone();
    alt(&mut app, 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    run_master_ok(&mut app);
    wait_remote(&mut app);
    assert!(!app.is_connecting());
    assert!(
        app.status.as_deref().unwrap_or("").contains("연결 실패"),
        "{:?}",
        app.status
    );
    assert!(!app.panels[1].location.is_remote());
    assert_eq!(app.panels[1].cwd, before);
}

#[test]
fn picking_local_returns_to_the_last_local_dir() {
    let (_t, mut app, _f) = env();
    let local = app.panels[1].cwd.clone();
    connect_prod(&mut app);
    alt(&mut app, 2);
    press(&mut app, KeyCode::Home); // 로컬
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert!(!app.panels[1].location.is_remote());
    assert_eq!(app.panels[1].cwd, local);
    assert!(names(&app, 1).contains(&"f.txt".to_string()));
}

#[test]
fn ssh_command_connects_the_active_panel_and_local_returns() {
    let (_t, mut app, _f) = env();
    let local = app.panels[0].cwd.clone();
    submit(&mut app, "ssh web:/srv/data/sub");
    wait_remote(&mut app);
    assert!(app.panels[0].location.is_remote());
    assert_eq!(app.panels[0].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(names(&app, 0), vec!["..", "deep.txt"]);
    assert!(app.cmdline.is_none() && !app.has_pending_shell());
    submit(&mut app, "local");
    wait_remote(&mut app);
    assert!(!app.panels[0].location.is_remote());
    assert_eq!(app.panels[0].cwd, local);
}

#[test]
fn ssh_command_uses_server_name_and_start_path() {
    let (_t, mut app, _f) = env();
    submit(&mut app, "ssh prod");
    wait_remote(&mut app);
    assert_eq!(app.panels[0].cwd, PathBuf::from("/srv/data"));
    assert_eq!(app.panels[0].location.session().unwrap().name, "prod");
}

/// Panel 0's server: name, address and port.
fn server_of(app: &App) -> (String, String, Option<u16>) {
    let s = app.panels[0].location.session().expect("a server");
    (s.name.clone(), s.target.host.clone(), s.target.port)
}

#[test]
fn ssh_command_takes_a_port_and_a_user() {
    for (line, name, host, port) in [
        ("ssh web -p 2222", "web -p 2222", "web", Some(2222)),
        (
            "ssh -p 2222 -l root web:/srv/data/sub",
            "web -l root -p 2222",
            "root@web",
            Some(2222),
        ),
        (
            "ssh choi@box.example -p 22",
            "choi@box.example -p 22",
            "choi@box.example",
            Some(22),
        ),
        // of a server hdir knows the rest stays
        ("ssh prod -l root", "prod -l root", "root@prod-web", None),
    ] {
        let (_t, mut app, _f) = env();
        submit(&mut app, line);
        wait_remote(&mut app);
        assert_eq!(server_of(&app), (name.into(), host.into(), port), "{line}");
        // its name opens the same server again
        submit(&mut app, "local");
        submit(&mut app, &format!("ssh {name}"));
        wait_remote(&mut app);
        assert_eq!(server_of(&app), (name.into(), host.into(), port), "{name}");
        submit(&mut app, "local");
        submit(&mut app, &format!("ssh {name}:/srv/data/sub"));
        wait_remote(&mut app);
        assert_eq!(server_of(&app), (name.into(), host.into(), port), "{name}");
        assert_eq!(app.panels[0].cwd, PathBuf::from("/srv/data/sub"));
    }
}

#[test]
fn ssh_command_keeps_the_start_folder_and_theme_of_a_known_server() {
    let (_t, mut app, _f) = env();
    submit(&mut app, "ssh prod");
    wait_remote(&mut app);
    let plain = app.panel_theme(0).name;
    assert_ne!(plain, app.theme.name);
    submit(&mut app, "ssh prod -p 2222");
    wait_remote(&mut app);
    assert_eq!(server_of(&app).2, Some(2222));
    assert_eq!(app.panels[0].cwd, PathBuf::from("/srv/data"));
    assert_eq!(app.panel_theme(0).name, plain);
}

#[test]
fn ssh_command_opens_a_known_name_that_looks_like_an_option() {
    let (_t, mut app, _f) = env();
    app.settings.config.servers[0].name = Some("My Server -p".into());
    submit(&mut app, "ssh My Server -p");
    wait_remote(&mut app);
    assert_eq!(server_of(&app).0, "My Server -p");
}

#[test]
fn ssh_command_says_what_it_does_not_take_and_connects_nowhere() {
    for (line, want) in [
        ("ssh -A web", "-A"),
        ("ssh web -p 70000", "70000"),
        ("ssh web uptime", "사용법"),
        ("ssh web -p 22 uptime", "사용법"),
    ] {
        let (_t, mut app, _f) = env();
        submit(&mut app, line);
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains(want), "{line}: {said}");
        assert!(!app.is_connecting() && !app.panels[0].location.is_remote());
        assert!(!app.has_pending_shell() && app.fail_box.is_empty());
    }
}

#[test]
fn ssh_command_without_host_shows_usage_and_local_on_local_is_a_noop() {
    let (_t, mut app, _f) = env();
    submit(&mut app, "ssh");
    assert!(
        app.status.as_deref().unwrap_or("").contains("ssh"),
        "{:?}",
        app.status
    );
    assert!(!app.is_connecting());
    let cwd = app.panels[0].cwd.clone();
    submit(&mut app, "local");
    assert_eq!(app.panels[0].cwd, cwd);
    assert!(!app.has_pending_shell());
}

#[test]
fn enter_and_backspace_navigate_remote_paths() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down); // sub
    press(&mut app, KeyCode::Enter);
    assert!(app.panels[1].loading.is_some(), "loads asynchronously");
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(names(&app, 1), vec!["..", "deep.txt"]);
    press(&mut app, KeyCode::Backspace);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
    assert_eq!(name_at(&app, 1), "sub", "cursor returns to the dir we left");
}

#[test]
fn disconnect_is_marked_and_enter_reconnects() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    f.down.store(true, Ordering::SeqCst);
    f.master_up.store(false, Ordering::SeqCst);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // into sub: ssh dies
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"), "stays put");
    assert_eq!(app.panels[1].error.as_deref(), Some(disconnected_msg()));
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
    assert!(!app.panels[1].location.session().unwrap().is_alive());
    // network is back, master gone: Enter asks for auth again
    f.down.store(false, Ordering::SeqCst);
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert!(app.has_pending_master());
    run_master_ok(&mut app);
    wait_remote(&mut app);
    assert!(app.panels[1].location.session().unwrap().is_alive());
    assert!(app.panels[1].error.is_none(), "{:?}", app.panels[1].error);
    assert_eq!(names(&app, 1)[1], "sub");
}

/// HDIR-358: a reconnect reads the server's panels again while the
/// disk usage window's jump is still on its way.
#[test]
fn a_reload_by_a_reconnect_keeps_the_disk_usage_jump() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let counted = |app: &mut App| {
        let start = Instant::now();
        while app.du.as_ref().is_some_and(|d| d.running()) {
            assert!(start.elapsed() < Duration::from_secs(30), "du timed out");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    app.panel_action(crate::keymap::Action::DiskUsage);
    counted(&mut app);
    // into `sub`, so that the jump leaves the folder the panel shows
    press(&mut app, KeyCode::Home);
    for _ in 0..3 {
        let at = app.du.as_ref().and_then(|d| d.selected());
        if at.is_some_and(|r| r.name == "sub") {
            break;
        }
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    counted(&mut app);
    let gate = f.list_gate.lock().unwrap();
    press(&mut app, KeyCode::Char('o'));
    assert!(app.window_jump.is_some(), "the panel is reading");
    app.reload_remote_panels();
    assert_eq!(
        app.window_jump.map(|(_, id)| id),
        app.panels[1].loading.as_ref().map(|r| r.id)
    );
    drop(gate);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(name_at(&app, 1), "deep.txt");
    assert!(
        !app.du_takes_keys(),
        "the files get the keys as the move arrives"
    );
    assert!(app.window_jump.is_none());
}

/// HDIR-377: Enter into `sub` on the server, its listing still on
/// its way; the id of that load.
fn enter_sub(app: &mut App) -> u64 {
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    app.panels[1].loading.as_ref().expect("on its way").id
}

#[test]
fn a_reconnect_asks_for_a_pending_move_again() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let gate = f.list_gate.lock().unwrap();
    let old = enter_sub(&mut app);
    app.reload_remote_panels();
    let req = app.panels[1].loading.clone().expect("on its way");
    assert_eq!(req.dir, PathBuf::from("/srv/data/sub"));
    assert_eq!(req.kind, crate::panel::LoadKind::Enter);
    assert_ne!(req.id, old);
    drop(gate);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(names(&app, 1), vec!["..", "deep.txt"]);
}

#[test]
fn a_reconnect_asks_only_for_the_newest_move() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let gate = f.list_gate.lock().unwrap();
    press(&mut app, KeyCode::Backspace); // up, to /srv
    let old = enter_sub(&mut app);
    app.reload_remote_panels();
    // the newest, an Enter into `sub`; not the move up before it
    let req = app.panels[1].loading.clone().expect("on its way");
    assert_eq!(req.kind, crate::panel::LoadKind::Enter);
    assert_eq!(req.dir, PathBuf::from("/srv/data/sub"));
    assert_ne!(req.id, old);
    drop(gate);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
}

/// Meanwhile on the server: `sub` is gone, a file is new.
fn lose_sub(f: &FakeSsh) {
    script(f, |a| {
        let cmd = crate::testutil::remote_cmd(a)?;
        let rest = cmd.strip_prefix("cd -- ")?;
        match rest.split(" && ").next()?.trim_matches('\'') {
            "/srv/data/sub" => Some(CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: b"cd: no such directory\n".to_vec(),
            }),
            "/srv/data" => Some(out(0, "f\t5\t1700000000.0\t644\t\tnew.txt\0")),
            _ => None,
        }
    });
}

#[test]
fn a_move_asked_again_that_fails_reads_the_folder_shown_again() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    lose_sub(&f);
    enter_sub(&mut app);
    app.reload_remote_panels();
    assert_eq!(
        app.panels[1].loading.as_ref().map(|r| r.dir.clone()),
        Some(PathBuf::from("/srv/data/sub"))
    );
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
    assert_eq!(names(&app, 1), vec!["..", "new.txt"]);
    assert!(app.panels[1].error.is_none(), "{:?}", app.panels[1].error);
}

#[test]
fn a_jump_asked_again_that_fails_reads_the_folder_shown_again() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    lose_sub(&f);
    let old = enter_sub(&mut app);
    app.window_jump = Some((crate::toolwin::Kind::DiskUsage, old));
    app.reload_remote_panels();
    wait_remote(&mut app);
    assert_eq!(names(&app, 1), vec!["..", "new.txt"]);
    assert!(app.panels[1].error.is_none(), "{:?}", app.panels[1].error);
    assert!(app.window_jump.is_none());
}

#[test]
fn a_reconnect_reloads_a_panel_that_is_only_reloading() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let gate = f.list_gate.lock().unwrap();
    app.reload_panel(1, None);
    let old = app.panels[1].loading.as_ref().map(|r| r.id);
    app.reload_remote_panels();
    let req = app.panels[1].loading.clone().expect("on its way");
    assert_eq!(req.kind, crate::panel::LoadKind::Reload);
    assert_eq!(req.dir, PathBuf::from("/srv/data"));
    assert_ne!(Some(req.id), old);
    assert!(app.asked_again[1].is_none());
    drop(gate);
    wait_remote(&mut app);
}

#[test]
fn what_follows_a_load_follows_the_move_asked_again() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let gate = f.list_gate.lock().unwrap();
    let old = enter_sub(&mut app);
    app.goto_hidden[1] = Some(old);
    let gone = crate::panel::Vanished {
        name: "x".into(),
        file: false,
    };
    app.leaving[1] = Some((old, gone));
    app.reload_remote_panels();
    let new = app.panels[1].loading.as_ref().map(|r| r.id);
    assert_ne!(new, Some(old));
    assert_eq!(app.goto_hidden[1], new);
    assert_eq!(app.leaving[1].as_ref().map(|l| l.0), new);
    drop(gate);
    wait_remote(&mut app);
}

/// A `cd` typed after the move must not take the move asked again for
/// a newer one.
#[test]
fn a_waiting_cd_is_not_cancelled_by_a_move_asked_again() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let gate = f.list_gate.lock().unwrap();
    enter_sub(&mut app);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    app.cd_wait = Duration::ZERO;
    app.cd_lookup = Arc::new(move |_: &std::path::Path, _: &std::path::Path| {
        let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(60));
        Err("lookup says no".to_string())
    });
    let cwd = app.panels[1].cwd.clone();
    app.cd_to_path(cwd, PathBuf::from("x"));
    assert!(app.cd_waiting());
    app.reload_remote_panels();
    release.send(()).unwrap();
    app.cd_await_answer();
    app.tick_cd();
    assert_eq!(app.status.as_deref(), Some("lookup says no"));
    drop(gate);
    wait_remote(&mut app);
}

#[test]
fn reconnect_with_a_live_master_needs_no_terminal() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    app.panels[1].location.session().unwrap().set_alive(false);
    press(&mut app, KeyCode::Enter);
    wait_remote(&mut app);
    assert!(!app.has_pending_master());
    assert!(app.panels[1].location.session().unwrap().is_alive());
    assert!(f.interactive.lock().unwrap().is_empty());
}

// ---- HDIR-38: remote mkdir / rename / delete ----

fn rename_to(app: &mut App, new: &str) {
    press(app, KeyCode::F(2));
    for _ in 0..40 {
        press(app, KeyCode::Backspace);
    }
    type_str(app, new);
    press(app, KeyCode::Enter);
}

#[test]
fn remote_f7_makes_the_dir_over_ssh_and_is_undoable() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "new dir");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("폴더 생성 중…"));
    assert!(app.task.is_some(), "runs on a worker");
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(cmds(&f), vec!["mkdir -- '/srv/data/new dir'".to_string()]);
    assert_eq!(app.status.as_deref(), Some("폴더 생성: new dir"));
    assert_eq!(app.undo.len(), 1);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(cmds(&f)[1], "rmdir -- '/srv/data/new dir'");
    assert_eq!(
        app.status.as_deref(),
        Some("되돌림: 폴더 생성 취소 new dir")
    );
}

#[test]
fn remote_shift_f7_makes_the_file_over_ssh_and_is_undoable() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    app.panel_action(Action::NewFile);
    type_str(&mut app, "it's new");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("파일 생성 중…"));
    wait_idle(&mut app);
    wait_remote(&mut app);
    let s = |b: Vec<u8>| String::from_utf8(b).unwrap();
    let p = b"/srv/data/it's new";
    assert_eq!(cmds(&f), vec![s(crate::remote::new_file_cmd(p))]);
    assert_eq!(app.status.as_deref(), Some("파일 생성: it's new"));
    ctrl_z(&mut app);
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(cmds(&f)[1], s(crate::remote::rm_empty_cmd(p)));
    app.panel_action(Action::NewFile);
    type_str(&mut app, "a/b");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(cmds(&f).len(), 2, "invalid name never reaches ssh");
}

#[test]
fn remote_f7_with_weird_names_stays_quoted_and_rejects_slashes() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "한글 'q' -x");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(
        cmds(&f),
        vec!["mkdir -- '/srv/data/한글 '\\''q'\\'' -x'".to_string()]
    );
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "a/b");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(cmds(&f).len(), 1, "invalid name never reaches ssh");
    assert!(app.status.as_deref().unwrap().starts_with("오류"));
}

#[test]
fn remote_f7_failure_is_reported_without_undo_entry() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("mkdir"))
            .map(|_| CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: b"mkdir: cannot create directory 'x': File exists\n".to_vec(),
            })
    });
    connect_prod(&mut app);
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("File exists"));
    assert_eq!(app.undo.len(), 0);
}

#[test]
fn remote_f2_renames_without_clobbering_and_undo_moves_back() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    rename_to(&mut app, "b c.txt");
    assert_eq!(app.status.as_deref(), Some("이름 변경 중…"));
    wait_idle(&mut app);
    wait_remote(&mut app);
    let fwd = crate::remote::rename_cmd(b"/srv/data/a.txt", b"/srv/data/b c.txt");
    assert_eq!(cmds(&f), vec![String::from_utf8(fwd).unwrap()]);
    assert_eq!(app.status.as_deref(), Some("이름 변경: b c.txt"));
    assert_eq!(app.undo.len(), 1);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    let back = crate::remote::rename_cmd(b"/srv/data/b c.txt", b"/srv/data/a.txt");
    assert_eq!(cmds(&f)[1], String::from_utf8(back).unwrap());
    assert_eq!(
        app.status.as_deref(),
        Some("되돌림: 이름 변경 b c.txt → a.txt")
    );
}

#[test]
fn remote_f2_onto_an_existing_name_is_an_error() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -e"))
            .map(|_| out(crate::remote::RENAME_EXISTS, ""))
    });
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    rename_to(&mut app, "sub");
    wait_idle(&mut app);
    assert_eq!(app.status.as_deref(), Some("오류: 이미 존재함: sub"));
    assert_eq!(app.undo.len(), 0);
}

#[test]
fn remote_f8_asks_with_a_danger_dialog_naming_the_server() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' ')); // sub
    press(&mut app, KeyCode::Char(' ')); // a.txt
    press(&mut app, KeyCode::F(8));
    let (selected, message) = red_question(&app);
    assert_eq!(selected, 1, "Cancel is highlighted");
    assert_eq!(
        message,
        vec![permanent_head(2), "a.txt".to_string(), "sub".to_string()]
    );
    let Some((Dialog::Choice { title, .. }, PendingAction::RemoteDelete { .. })) = &app.dialog
    else {
        panic!("expected the remote delete question: {:?}", app.dialog);
    };
    assert_eq!(title, "영구 삭제 (원격: prod)");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert!(cmds(&f).is_empty(), "cancel deletes nothing");
}

#[test]
fn a_bare_enter_on_remote_f8_deletes_nothing_and_a_quick_one_is_ignored() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(8));
    assert_eq!(red_question(&app).0, 1);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.task.is_none(), "cancelled");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(red_question(&app).0, 0, "`y` only moves to Delete");
    perm_delete::later(crate::dialog::SETTLE_MS - 1);
    press(&mut app, KeyCode::Enter);
    assert_eq!(red_question(&app).0, 0, "too soon: still asking");
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
    perm_delete::later(crate::dialog::SETTLE_MS);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(
        cmds(&f).iter().filter(|c| c.contains("rm -rf --")).count(),
        1
    );
}

#[test]
fn remote_f8_confirm_runs_rm_rf_and_is_not_undoable() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' ')); // a.txt
    press(&mut app, KeyCode::Char(' ')); // 한글 b.txt
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    assert_eq!(app.status.as_deref(), Some("영구 삭제 중… (Esc 취소)"));
    wait_idle(&mut app);
    wait_remote(&mut app);
    let rm: Vec<String> = cmds(&f)
        .into_iter()
        .filter(|c| c.contains("rm -rf --"))
        .collect();
    let want =
        crate::remote::delete_cmd(b"/srv/data", &["a.txt".as_bytes(), "한글 b.txt".as_bytes()]);
    assert_eq!(rm, vec![String::from_utf8(want).unwrap()]);
    assert_eq!(
        app.status.as_deref(),
        Some("영구 삭제: 2개 (원격 삭제는 되돌릴 수 없음)")
    );
    assert_eq!(app.undo.len(), 0);
    assert!(app.panels[1].selected.is_empty());
    ctrl_z(&mut app);
    assert_eq!(app.status.as_deref(), Some("되돌릴 작업 없음"));
}

#[test]
fn remote_f8_refuses_the_remote_home_directory() {
    let (_t, mut app, f) = env();
    // the delete script itself refuses (it resolves $HOME on the host)
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.contains("rm -rf --"))
            .map(|_| out(crate::remote::DELETE_PROTECTED, ""))
    });
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down); // sub == $HOME
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("삭제 거부"));
    assert!(app.status.as_deref().unwrap().contains("홈 디렉터리"));
}

#[test]
fn remote_shift_f8_asks_the_red_two_button_question_that_defaults_to_cancel() {
    for code in [KeyCode::F(8), KeyCode::Delete] {
        let (_t, mut app, f) = env();
        connect_prod(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // a.txt
        press_mods(&mut app, code, KeyModifiers::SHIFT);
        let Some((
            Dialog::Choice {
                title,
                danger,
                selected,
                ..
            },
            PendingAction::RemoteDelete { .. },
        )) = app.dialog.clone()
        else {
            panic!("expected the remote delete dialog: {:?}", app.dialog);
        };
        assert!(danger);
        assert_eq!(selected, 1, "Cancel is highlighted");
        assert_eq!(title, "영구 삭제 (원격: prod)");
        assert!(app.job.is_none(), "no local delete job on a remote panel");
        // a bare Enter deletes nothing
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        wait_idle(&mut app);
        assert_eq!(
            cmds(&f).iter().filter(|c| c.contains("rm -rf --")).count(),
            0
        );
        // Left, a quiet moment, Enter deletes
        thread_local! {
            static BASE: Instant = Instant::now();
            static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
        }
        fn mono() -> Instant {
            BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
        }
        app.mono = mono;
        app.mono_epoch = BASE.with(|b| *b);
        press_mods(&mut app, code, KeyModifiers::SHIFT);
        press(&mut app, KeyCode::Left);
        MS.with(|m| m.set(m.get() + 1000));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("영구 삭제 중… (Esc 취소)"));
        wait_idle(&mut app);
        wait_remote(&mut app);
        let rm = cmds(&f)
            .into_iter()
            .filter(|c| c.contains("rm -rf --"))
            .count();
        assert_eq!(rm, 1);
        assert!(app.job.is_none());
    }
}

#[test]
fn a_remote_delete_question_comes_back_on_cancel_and_not_yet_settled() {
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        let (_t, mut app, f) = env();
        connect_prod(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down); // a.txt
        perm_delete::use_fake_time(&mut app);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(red_question(&app).0, 0, "on Delete");
        let (_tx, rx) = std::sync::mpsc::channel();
        app.task = Some(BgTask {
            rx,
            kind: BgKind::Undo,
        });
        app.give_up_on_jobs();
        app.request_quit();
        app.request_quit();
        perm_delete::later(crate::dialog::SETTLE_MS + 50);
        press(&mut app, no);
        assert_eq!(red_question(&app).0, 1, "back on Cancel");
        press(&mut app, KeyCode::Char('y'));
        app.task = None;
        press(&mut app, KeyCode::Enter);
        assert_eq!(red_question(&app).0, 0, "too soon: still asking");
        assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
        assert!(matches!(
            app.dialog,
            Some((_, PendingAction::RemoteDelete { .. }))
        ));
    }
}

#[test]
fn remapped_dialog_keys_still_answer_the_remote_and_trash_delete_questions() {
    const KEYS: &str = "[keys.dialog]\nconfirm = [\"Ctrl+J\"]\ncancel = [\"q\"]\n";
    let ctrl_j = |app: &mut App| press_mods(app, KeyCode::Char('j'), KeyModifiers::CONTROL);
    let (_t, mut app, f) = env();
    let cfg = config_with(KEYS);
    app.configure(Some(cfg.path().to_path_buf()), None);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.dialog.is_none(), "the bound cancel key");
    press(&mut app, KeyCode::F(8));
    ctrl_j(&mut app);
    assert!(app.dialog.is_none(), "confirm on Cancel cancels");
    assert!(app.task.is_none(), "nothing was started");
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Left);
    perm_delete::later(1000);
    ctrl_j(&mut app);
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(
        cmds(&f).iter().filter(|c| c.contains("rm -rf --")).count(),
        1
    );

    let (_t, mut app, fake) = fixture_trash();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let root = app.panels[0].cwd.clone();
    trash_files(&fake, &[root.join("f.txt")]);
    enter_trash(&mut app);
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.dialog.is_none() && fake.count() == 1);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Left);
    perm_delete::later(1000);
    ctrl_j(&mut app);
    wait_idle(&mut app);
    assert_eq!(fake.count(), 0);
}

#[test]
fn remote_ops_are_refused_while_another_task_runs() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "nope");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    assert!(cmds(&f).is_empty());
}

#[test]
fn remote_ops_on_a_dropped_connection_say_so() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    f.down.store(true, Ordering::SeqCst);
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(
        app.status.as_deref(),
        Some(&format!("오류: {}", disconnected_msg())[..])
    );
    assert!(!app.panels[1].location.session().unwrap().is_alive());
}

// ---- HDIR-39: remote preview and F3 ----

/// Serve `size\nbody` for preview commands.
fn serve_files(f: &FakeSsh, body: &'static str) {
    script(f, move |a| {
        let c = crate::testutil::remote_cmd(a)?;
        if c.starts_with("if [ -d ") {
            return Some(out(0, &format!("{}\n{body}", body.len())));
        }
        None
    });
}

fn wait_preview(app: &mut App) {
    let start = Instant::now();
    while app.preview_shown().is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "preview timeout");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn dev_preview_of_a_remote_file_reads_the_head_over_ssh() {
    let (_t, mut app, f) = env();
    serve_files(&f, "hello 한글\nline2\n");
    app.preview_debounce = Duration::ZERO;
    app.set_mode(Mode::Dev);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    wait_preview(&mut app);
    assert_eq!(
        app.preview_shown(),
        Some(&Preview::Text {
            lines: vec!["hello 한글".into(), "line2".into()],
            truncated: false
        })
    );
    let want = crate::remote::preview_cmd(
        &crate::remote::RemoteOs::Linux,
        b"/srv/data/a.txt",
        65536 + 3,
    );
    assert!(cmds(&f).contains(&String::from_utf8(want).unwrap()));
}

#[test]
fn dev_preview_of_a_remote_dir_shows_an_entry_count() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(crate::remote::PREVIEW_DIR, "1\n"))
    });
    app.preview_debounce = Duration::ZERO;
    app.set_mode(Mode::Dev);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down); // sub (counted remotely)
    wait_preview(&mut app);
    assert_eq!(
        app.preview_shown(),
        Some(&Preview::Info("원격 디렉터리 · 항목 1개".into()))
    );
}

#[test]
fn quick_view_of_a_remote_panel_reads_the_head_over_ssh() {
    let (_t, mut app, f) = env();
    serve_files(&f, "remote quick 한글\n");
    app.preview_debounce = Duration::ZERO;
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    let before = cmds(&f).len();
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    wait_preview(&mut app);
    assert_eq!(
        app.preview_shown(),
        Some(&Preview::Text {
            lines: vec!["remote quick 한글".into()],
            truncated: false
        })
    );
    assert!(cmds(&f).len() > before);
    let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
    assert!(rows.contains("미리보기:a.txt"), "{rows}");
    assert!(rows.contains("remotequick한글"), "{rows}");
    // the remote panel is still the remote listing, one half only
    assert!(app.panels[1].location.is_remote());
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
}

#[test]
fn the_third_column_makes_no_remote_preview_reads_but_keeps_its_commands() {
    let (_t, mut app, f) = env();
    serve_files(&f, "remote text\n");
    app.preview_debounce = Duration::ZERO;
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    let before = cmds(&f).len();
    let text = draw_app(&mut app, 200, 30).join("\n").replace(' ', "");
    assert!(text.contains("┌명령"), "the column is on: {text}");
    for _ in 0..20 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!app.preview_pending());
    assert!(app.preview_shown().is_none());
    assert_eq!(cmds(&f).len(), before, "no read over ssh");
    let text = draw_app(&mut app, 200, 30).join("\n").replace(' ', "");
    assert!(!text.contains("미리보기:"), "{text}");
    // Quick View is the user's own opt-in: it still reads
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    wait_preview(&mut app);
    assert!(cmds(&f).len() > before);
}

#[test]
fn remote_preview_is_not_confused_with_a_local_file_of_the_same_path() {
    let (_t, mut app, f) = env();
    serve_files(&f, "remote text\n");
    app.preview_debounce = Duration::ZERO;
    app.set_mode(Mode::Dev);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    wait_preview(&mut app);
    assert!(
        matches!(app.preview_shown(), Some(Preview::Text { lines, .. }) if lines[0] == "remote text")
    );
}

fn wait_viewer(app: &mut App) {
    let start = Instant::now();
    while matches!(
        app.viewer.as_ref().map(|v| &v.content),
        Some(viewer::Content::Loading)
    ) {
        assert!(start.elapsed() < Duration::from_secs(30), "viewer timeout");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn remote_f3_views_the_head_with_the_4_mib_cap() {
    let (_t, mut app, f) = env();
    serve_files(&f, "first\nsecond\n");
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_some());
    wait_viewer(&mut app);
    let v = app.viewer.as_ref().unwrap();
    assert_eq!(v.path, PathBuf::from("/srv/data/a.txt"));
    assert!(
        matches!(&v.content, viewer::Content::Text { lines, .. } if lines == &["first", "second"])
    );
    let want = crate::remote::preview_cmd(
        &crate::remote::RemoteOs::Linux,
        b"/srv/data/a.txt",
        4 * 1024 * 1024 + 3,
    );
    assert!(cmds(&f).contains(&String::from_utf8(want).unwrap()));
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
}

#[test]
fn remote_f3_on_a_json_file_shows_the_tree() {
    let (_t, mut app, f) = env();
    serve_files(&f, "{\"a\": {\"b\": 12345678901234567890123}}\n");
    connect_prod(&mut app);
    let session = app.active_panel().location.session().cloned().unwrap();
    app.view_remote(session, PathBuf::from("/srv/data/a.json"));
    wait_viewer(&mut app);
    let tree = app.viewer.as_ref().unwrap().fold_view().expect("a tree");
    let want = [
        "[-] a.json:",
        "  [-] a:",
        "        b: 12345678901234567890123",
    ];
    assert_eq!(tree.lines(), want);
}

#[test]
fn remote_f3_on_a_special_file_says_so_and_on_a_dir_does_nothing() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(crate::remote::PREVIEW_SPECIAL, ""))
    });
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down); // sub (dir)
    press(&mut app, KeyCode::F(3));
    assert!(app.viewer.is_none());
    press(&mut app, KeyCode::Down); // a.txt, reported special
    press(&mut app, KeyCode::F(3));
    wait_viewer(&mut app);
    assert!(matches!(&app.viewer.as_ref().unwrap().content,
        viewer::Content::Message(m) if m.contains("특수 파일")));
}

#[test]
fn remote_f3_error_is_shown_in_the_viewer() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: b"wc: x: Permission denied\n".to_vec(),
            })
    });
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(3));
    wait_viewer(&mut app);
    assert!(matches!(&app.viewer.as_ref().unwrap().content,
        viewer::Content::Message(m) if m.contains("Permission denied")));
}

// ---- HDIR-40: remote F4 edit and Enter / open-with ----

pub(super) type Uploads = Arc<Mutex<Vec<(String, String)>>>;

/// Fake scp: downloads create `<dest dir>/<basename>` containing
/// `body`; uploads answer `up` and are recorded with the local file's
/// content at that moment.
/// The stamp the fake host reports for any file.
const REMOTE_STAMP: &str = "7 99 4 1234 4";

pub(super) fn scp_hook(f: &FakeSsh, body: &'static str, up: CmdOutput) -> Uploads {
    let uploads: Uploads = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::clone(&uploads);
    script(f, move |a| {
        if a[0] != "scp" {
            // the upload's resolve and mktemp scripts (see remote_ops)
            let c = crate::testutil::remote_cmd(a)?;
            let unq = |q: &str| q[1..q.len() - 1].replace("'\\''", "'");
            if c.starts_with("f=") {
                return Some(out(0, REMOTE_STAMP));
            }
            if let Some(r) = c.strip_prefix("p=") {
                let q = r.split_once("; n=0\n").unwrap().0;
                return Some(out(0, &format!("{}\0", unq(q))));
            }
            if let Some(r) = c.split_once("t=$(mktemp ").map(|(_, r)| r) {
                let q = r.split_once(") || exit 1").unwrap().0;
                return Some(out(0, &format!("{}\0", unq(q).replace("XXXXXX", "Ab12Cd"))));
            }
            return None;
        }
        let (src, dst) = (&a[a.len() - 2], &a[a.len() - 1]);
        if dst.starts_with("prod-web:") {
            let content = fs::read_to_string(src).unwrap_or_default();
            rec.lock().unwrap().push((dst.clone(), content));
            return Some(up.clone());
        }
        let name = src.rsplit('/').next().unwrap();
        fs::write(Path::new(dst).join(name), body).unwrap();
        Some(out(0, ""))
    });
    uploads
}

/// Editor fake: remembers (path, content before, dir mode), then
/// writes `after` (nothing when `None`).
pub(super) fn edit_with(app: &mut App, after: Option<&'static str>) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    app.editor_runner = Arc::new(move |argv: &[OsString]| {
        use std::os::unix::fs::PermissionsExt;
        let p = PathBuf::from(argv.last().unwrap());
        let mode = p.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777;
        s2.lock().unwrap().push(format!(
            "{}|{}|{:o}",
            p.display(),
            fs::read_to_string(&p).unwrap(),
            mode
        ));
        if let Some(a) = after {
            fs::write(&p, a).unwrap();
        }
        Ok(())
    });
    seen
}

pub(super) fn wait_uploads(app: &mut App) {
    let start = Instant::now();
    while app.has_uploads() {
        assert!(start.elapsed() < Duration::from_secs(30), "upload timeout");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Connected, cursor on a.txt, editor "ed".
pub(super) fn edit_env() -> (TempDir, App, Arc<FakeSsh>) {
    let (t, mut app, f) = env();
    app.editor_vars = (None, Some("ed".into()));
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    (t, app, f)
}

fn f4_and_download(app: &mut App) {
    press(app, KeyCode::F(4));
    assert_eq!(app.status.as_deref(), Some("접근 권한 확인 중…"));
    wait_idle(app);
}

#[test]
fn remote_f4_downloads_edits_and_uploads_a_changed_file() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    let seen = edit_with(&mut app, Some("edited"));
    f4_and_download(&mut app);
    assert!(app.has_pending_edit());
    app.run_edit(|f| Ok(f()));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (path, rest) = seen[0].split_once('|').unwrap();
    assert!(
        path.ends_with("/a.txt") && !path.starts_with("/srv"),
        "{path}"
    );
    assert_eq!(rest, "orig|700", "private dir, downloaded content");
    assert_eq!(
        app.status.as_deref(),
        Some("변경 확인 중…: a.txt"),
        "hashing runs on a worker"
    );
    wait_uploads(&mut app);
    let ups = ups.lock().unwrap().clone();
    assert_eq!(ups.len(), 1);
    assert_eq!(ups[0].0, "prod-web:/srv/data/.hdir-edit.Ab12Cd");
    assert_eq!(ups[0].1, "edited");
    let tmp = ups[0].0.strip_prefix("prod-web:").unwrap();
    let want = crate::remote::replace_cmd(
        &crate::remote::RemoteOs::Linux,
        tmp.as_bytes(),
        b"/srv/data/a.txt",
        6,
        REMOTE_STAMP.as_bytes(),
    );
    assert!(cmds(&f).contains(&String::from_utf8(want).unwrap()));
    assert_eq!(app.status.as_deref(), Some("편집 완료: a.txt (업로드됨)"));
    assert!(!Path::new(path).exists(), "temp copy removed after upload");
}

#[test]
fn remote_f4_without_changes_uploads_nothing_and_cleans_up() {
    for after in [None, Some("orig")] {
        let (_t, mut app, f) = edit_env();
        let ups = scp_hook(&f, "orig", out(0, ""));
        let seen = edit_with(&mut app, after);
        f4_and_download(&mut app);
        app.run_edit(|f| Ok(f()));
        wait_uploads(&mut app);
        assert!(ups.lock().unwrap().is_empty());
        assert_eq!(app.status.as_deref(), Some("편집 완료: a.txt (변경 없음)"));
        let path = seen.lock().unwrap()[0]
            .split('|')
            .next()
            .unwrap()
            .to_string();
        assert!(!Path::new(&path).exists());
    }
}

#[test]
fn remote_f4_upload_failure_keeps_the_temp_copy_and_names_it() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(
        &f,
        "orig",
        CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"scp: write failed: No space left on device\n".to_vec(),
        },
    );
    let seen = edit_with(&mut app, Some("precious edits"));
    f4_and_download(&mut app);
    app.run_edit(|f| Ok(f()));
    wait_uploads(&mut app);
    let path = seen.lock().unwrap()[0]
        .split('|')
        .next()
        .unwrap()
        .to_string();
    let status = app.status.clone().unwrap();
    assert!(status.starts_with("업로드 실패: a.txt"), "{status}");
    assert!(status.contains("No space left"), "{status}");
    assert!(status.contains(&path), "tells where the copy is: {status}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "precious edits");
    let tmp = ups.lock().unwrap()[0]
        .0
        .strip_prefix("prod-web:")
        .unwrap()
        .to_string();
    let rm = String::from_utf8(crate::remote::rm_file_cmd(tmp.as_bytes())).unwrap();
    assert!(cmds(&f).contains(&rm), "remote temp file cleaned up");
    fs::remove_dir_all(Path::new(&path).parent().unwrap()).unwrap();
}

#[test]
fn remote_f4_download_failure_is_an_error_and_starts_no_editor() {
    let (_t, mut app, f) = edit_env();
    script(&f, |a| {
        if crate::testutil::remote_cmd(a).is_some_and(|c| c.starts_with("f=")) {
            return Some(out(0, REMOTE_STAMP));
        }
        (a[0] == "scp").then(|| CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"scp: /srv/data/a.txt: Permission denied\n".to_vec(),
        })
    });
    press(&mut app, KeyCode::F(4));
    wait_idle(&mut app);
    assert!(!app.has_pending_edit());
    assert!(app.status.as_deref().unwrap().contains("Permission denied"));
}

#[test]
fn remote_f4_uploads_even_when_the_editor_exits_with_an_error() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    app.editor_runner = Arc::new(|argv: &[OsString]| {
        fs::write(argv.last().unwrap(), "saved before crash").unwrap();
        Err("편집기가 오류로 종료됨 (종료 코드 1)".into())
    });
    f4_and_download(&mut app);
    app.run_edit(|f| Ok(f()));
    wait_uploads(&mut app);
    assert_eq!(ups.lock().unwrap()[0].1, "saved before crash");
}

#[test]
fn remote_f4_from_the_remote_viewer_edits_that_file() {
    let (_t, mut app, f) = edit_env();
    serve_files(&f, "view me");
    let ups = scp_hook(&f, "orig", out(0, ""));
    let hook_inner = f.hook.lock().unwrap().take().unwrap();
    // previews answer first, scp falls through to the scp hook
    let preview_answer = |a: &[String]| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(0, "7\nview me"))
    };
    script(&f, move |a| preview_answer(a).or_else(|| hook_inner(a)));
    edit_with(&mut app, Some("edited in viewer"));
    press(&mut app, KeyCode::F(3));
    wait_viewer(&mut app);
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.status.as_deref(), Some("내려받는 중…"));
    wait_idle(&mut app);
    assert!(app.has_pending_edit());
    app.run_edit(|f| Ok(f()));
    wait_uploads(&mut app);
    assert_eq!(ups.lock().unwrap()[0].1, "edited in viewer");
    assert!(app.viewer.is_some(), "viewer stays open and reloads");
}

#[test]
fn the_viewers_own_f4_waits_only_for_what_was_opened_over_it() {
    let (_t, mut app, f) = edit_env();
    serve_files(&f, "view me");
    scp_hook(&f, "orig", out(0, ""));
    let hook_inner = f.hook.lock().unwrap().take().unwrap();
    let preview_answer = |a: &[String]| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(0, "7\nview me"))
    };
    script(&f, move |a| preview_answer(a).or_else(|| hook_inner(a)));
    press(&mut app, KeyCode::F(3));
    wait_viewer(&mut app);
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Char('/'));
    assert!(app.viewer.as_ref().unwrap().input.is_some());
    wait_idle(&mut app);
    app.tick();
    assert!(!app.has_pending_edit(), "a search is being typed");
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("편집기"), "{note}");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_some());
    assert!(app.has_pending_edit());
}

#[test]
fn remote_f4_uploads_when_the_content_changed_but_size_and_mtime_were_restored() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    app.editor_runner = Arc::new(|argv: &[OsString]| {
        let p = PathBuf::from(argv.last().unwrap());
        let old = fs::metadata(&p).unwrap().modified().unwrap();
        fs::write(&p, "ORIG").unwrap(); // same length
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(old)
            .unwrap();
        Ok(())
    });
    f4_and_download(&mut app);
    app.run_edit(|f| Ok(f()));
    wait_uploads(&mut app);
    assert_eq!(ups.lock().unwrap().len(), 1, "content decides");
    assert_eq!(ups.lock().unwrap()[0].1, "ORIG");
}

#[test]
fn remote_f4_unchanged_after_an_editor_error_keeps_the_editor_message() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    app.editor_runner =
        Arc::new(|_: &[OsString]| Err("편집기가 오류로 종료됨 (종료 코드 1)".into()));
    f4_and_download(&mut app);
    app.run_edit(|f| Ok(f()));
    wait_uploads(&mut app);
    assert!(ups.lock().unwrap().is_empty());
    assert_eq!(
        app.status.as_deref(),
        Some("편집기가 오류로 종료됨 (종료 코드 1)")
    );
}

/// F4 edit of a.txt with `up` as the uploader (scp only serves the
/// download), left running after `run_edit`.
fn editing_with_uploader(
    up: impl Fn(&RemoteSession, &Path, &Path, &[u8]) -> Result<(), String> + Send + Sync + 'static,
) -> (TempDir, App, Arc<FakeSsh>) {
    let (t, mut app, f) = edit_env();
    scp_hook(&f, "orig", out(0, ""));
    app.uploader = Arc::new(up);
    edit_with(&mut app, Some("slow edit"));
    f4_and_download(&mut app);
    app.run_edit(|f| Ok(f()));
    assert!(app.has_uploads());
    (t, app, f)
}

/// a.txt is being written on the server until the sender is used.
fn saving_a_txt() -> (TempDir, App, Arc<FakeSsh>, std::sync::mpsc::Sender<()>) {
    let (go, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    let (t, app, f) = editing_with_uploader(move |_, _, _, _| {
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(30));
        Ok(())
    });
    (t, app, f, go)
}

#[test]
fn a_server_file_that_is_being_saved_is_not_edited_renamed_or_deleted() {
    let (_t, mut app, f, go) = saving_a_txt();
    wait_remote(&mut app);
    let wait = "저장하는 중: a.txt. 끝난 뒤에 다시 하세요";
    let before = f.calls.lock().unwrap().len();
    cursor_to(&mut app, "a.txt");
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.status.as_deref(), Some(wait), "edit");
    let here = app.panels[1].location.session().cloned().unwrap();
    app.status = None;
    app.start_remote_fetch(here, "/srv/data/a.txt".into(), FetchPurpose::ViewerEdit);
    assert_eq!(app.status.as_deref(), Some(wait), "edit from the viewer");
    rename_to(&mut app, "b.txt");
    assert_eq!(app.status.as_deref(), Some(wait), "rename");
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    assert_eq!(app.status.as_deref(), Some(wait), "delete");
    assert!(app.task.is_none());
    assert_eq!(f.calls.lock().unwrap().len(), before, "nothing was sent");
    // another file of that folder is free
    cursor_to(&mut app, "한글 b.txt");
    rename_to(&mut app, "c.txt");
    assert_eq!(app.status.as_deref(), Some("이름 변경 중…"));
    wait_idle(&mut app);
    go.send(()).unwrap();
    wait_uploads(&mut app);
    wait_remote(&mut app);
    press(&mut app, KeyCode::Home);
    cursor_to(&mut app, "a.txt");
    rename_to(&mut app, "b.txt");
    assert_eq!(app.status.as_deref(), Some("이름 변경 중…"), "saved: free");
    wait_idle(&mut app);
}

/// Ctrl+Z of a rename takes the name away too; it stays to be undone.
#[test]
fn a_rename_is_not_undone_while_that_file_is_being_saved() {
    let (_t, mut app, f, go) = saving_a_txt();
    wait_remote(&mut app);
    let session = app.panels[1].location.session().cloned().unwrap();
    app.undo.push(UndoOp::RemoteRename {
        session,
        from: "/srv/data/old.txt".into(),
        to: "/srv/data/a.txt".into(),
    });
    let before = f.calls.lock().unwrap().len();
    ctrl_z(&mut app);
    let wait = "저장하는 중: a.txt. 끝난 뒤에 다시 하세요";
    assert_eq!(app.status.as_deref(), Some(wait));
    assert!(app.task.is_none());
    assert_eq!(f.calls.lock().unwrap().len(), before);
    assert_eq!(app.undo.len(), 1);
    go.send(()).unwrap();
    wait_uploads(&mut app);
    wait_remote(&mut app);
    ctrl_z(&mut app);
    wait_idle(&mut app);
    assert_eq!(app.undo.len(), 0);
}

/// The new content comes with the rights and the owner the file had when it
/// was read: a change of them meanwhile would be lost.
#[test]
fn the_rights_of_a_file_that_is_being_saved_are_not_changed() {
    let (_t, mut app, f, go) = saving_a_txt();
    wait_remote(&mut app);
    let before = f.calls.lock().unwrap().len();
    let wait = "저장하는 중: a.txt. 끝난 뒤에 다시 하세요";
    cursor_to(&mut app, "a.txt");
    for (action, typed) in [
        (Action::Chmod, "644"),
        (Action::Chown, "me"),
        (Action::ToggleExec, ""),
    ] {
        app.status = None;
        app.panel_action(action);
        if !typed.is_empty() {
            for _ in 0..10 {
                press(&mut app, KeyCode::Backspace);
            }
            type_str(&mut app, typed);
            press(&mut app, KeyCode::Enter);
        }
        assert_eq!(app.status.as_deref(), Some(wait), "{action:?}");
        assert!(app.perm.is_none());
    }
    assert_eq!(f.calls.lock().unwrap().len(), before);
    go.send(()).unwrap();
}

/// The folder it lies in is not taken away either.
#[test]
fn what_is_being_saved_is_known_by_its_folder_and_by_its_server() {
    let (_t, app, _f, go) = saving_a_txt();
    let here = app.panels[1].location.session().cloned().unwrap();
    let saved = |s: &RemoteSession, p: &str| app.saving_in(s, &[p.into()]).is_some();
    assert!(saved(&here, "/srv/data/a.txt"));
    assert!(saved(&here, "/srv/data"));
    assert!(saved(&here, "/"));
    assert!(!saved(&here, "/srv/data/a.txt.bak"));
    assert!(!saved(&here, "/srv/data/sub"));
    // a second login on the same server, and another server
    let mut app = app;
    app.ssh_hosts = vec![crate::servers::SshHost {
        alias: "prod-web".into(),
        hostname: Some("192.0.2.7".into()),
        user: None,
        port: None,
        source: PathBuf::new(),
        line: 0,
    }];
    let mut target = here.target.clone();
    let login = |target| {
        RemoteSession::new(
            "x".into(),
            target,
            here.os.clone(),
            here.scp_mode,
            crate::testutil::FakeCmd::new(|_| crate::testutil::fail(1, "")),
        )
    };
    let saved = |target: &SshTarget| {
        let other = login(target.clone());
        app.saving_in(&other, &["/srv/data/a.txt".into()]).is_some()
    };
    assert!(saved(&target));
    target.host = "me@192.0.2.7".into();
    assert!(saved(&target), "the same computer under another name");
    target.port = Some(2222);
    assert!(!saved(&target));
    target.host = "elsewhere".into();
    target.port = None;
    assert!(!saved(&target));
    go.send(()).unwrap();
}

/// F6 would read a file that is half written, and delete it then.
#[test]
fn a_move_of_a_file_that_is_being_saved_starts_after_the_save() {
    let (t, mut app, _f, go) = saving_a_txt();
    wait_remote(&mut app);
    cursor_to(&mut app, "a.txt");
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    for _ in 0..20 {
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(app.job.is_none(), "it waits");
    let told = format!(
        "대기열에 넣음: 이동 (a.txt 저장이 끝나면 시작) · 목록 {}",
        app.jobs_keys()
    );
    assert_eq!(app.status.as_deref(), Some(told.as_str()));
    assert_eq!(app.queue.waiting(), 1);
    assert!(!t.path().join("a.txt").exists());
    go.send(()).unwrap();
    wait_uploads(&mut app);
    let start = Instant::now();
    while app.queue.waiting() > 0 || app.job.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn quitting_waits_for_a_running_upload() {
    let (_t, mut app, _f) = editing_with_uploader(|_, _, _, _| {
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    });
    let mut err = Vec::new();
    assert!(app.quit_uploads(Duration::from_secs(30), &mut || None, &mut err));
    // it only says it waits; nothing went wrong
    let text = String::from_utf8_lossy(&err).to_string();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("기다리는 중"), "{text}");
    assert!(!app.has_uploads());
}

#[test]
fn quit_timeout_keeps_the_edited_copy_and_reports_where_it_goes() {
    let (_t, mut app, _f) = editing_with_uploader(|_, local, _, _| {
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(fs::read_to_string(local).unwrap(), "slow edit");
        Ok(())
    });
    let mut err = Vec::new();
    assert!(
        !app.quit_uploads(Duration::from_millis(30), &mut || None, &mut err),
        "an unfinished upload fails the exit code"
    );
    let text = String::from_utf8(err).unwrap();
    assert!(text.contains("hdir: 업로드가 끝나지 않음: a.txt"), "{text}");
    assert!(
        text.contains("원격 대상: prod-web:/srv/data/a.txt"),
        "{text}"
    );
    let local = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("편집한 복사본: "))
        .expect("names the local copy");
    // the worker finishing later must not delete what was reported
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(fs::read_to_string(local).unwrap(), "slow edit");
    fs::remove_dir_all(Path::new(local).parent().unwrap()).unwrap();
}

#[test]
fn quit_reports_failed_uploads_with_their_kept_copies() {
    let (_t, mut app, _f) =
        editing_with_uploader(|_, _, _, _| Err("scp: No space left on device".into()));
    let start = Instant::now();
    while app.has_uploads() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.status.as_deref().unwrap().starts_with("업로드 실패"));
    let mut err = Vec::new();
    assert!(!app.quit_uploads(Duration::from_secs(1), &mut || None, &mut err));
    let text = String::from_utf8(err).unwrap();
    assert!(text.contains("No space left"), "{text}");
    assert!(
        text.contains("원격 대상: prod-web:/srv/data/a.txt"),
        "{text}"
    );
    let local = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("편집한 복사본: "))
        .unwrap();
    assert_eq!(fs::read_to_string(local).unwrap(), "slow edit");
    // reported once
    let mut again = Vec::new();
    assert!(app.quit_uploads(Duration::from_millis(10), &mut || None, &mut again));
    assert!(again.is_empty());
    fs::remove_dir_all(Path::new(local).parent().unwrap()).unwrap();
}

#[test]
fn remote_f4_is_refused_while_busy_and_on_directories() {
    let (_t, mut app, f) = edit_env();
    let (_tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
    app.task = None;
    app.status = None;
    press(&mut app, KeyCode::Up); // sub (dir)
    press(&mut app, KeyCode::F(4));
    assert!(app.task.is_none());
    let said = app.status.unwrap_or_default();
    assert!(said.starts_with("파일에 커서를"), "{said}");
    assert!(f.calls.lock().unwrap().iter().all(|a| a[0] != "scp"));
}

/// Launcher fake logging `kind argv @cwd`.
struct LaunchLog(Arc<Mutex<Vec<String>>>);

impl crate::launcher::Launcher for LaunchLog {
    fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(format!("run {} @{}", join(argv), cwd.display()));
        Ok(())
    }
    fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(format!("spawn {} @{}", join(argv), cwd.display()));
        Ok(())
    }
    fn wait_key(&self) {}
}

fn join(argv: &[OsString]) -> String {
    argv.iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join("|")
}

pub(super) fn launch_log(app: &mut App) -> Arc<Mutex<Vec<String>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    app.launcher = Arc::new(LaunchLog(Arc::clone(&log)));
    log
}

fn wait_log(log: &Arc<Mutex<Vec<String>>>, app: &mut App) -> Vec<String> {
    let start = Instant::now();
    while log.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30), "launch timeout");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    log.lock().unwrap().clone()
}

pub(super) fn txt_rule(wait: bool) -> crate::assoc::AssocTable {
    crate::assoc::AssocTable::from_rules(vec![AssocRule {
        ext: Some(vec!["txt".into()]),
        glob: None,
        cmd: "cat {}".into(),
        wait,
        background: false,
        name: None,
    }])
    .0
}

#[test]
fn remote_enter_runs_a_rule_on_a_downloaded_copy_and_removes_it_after() {
    let (_t, mut app, f) = edit_env();
    let ups = scp_hook(&f, "orig", out(0, ""));
    let log = launch_log(&mut app);
    app.settings.assoc = txt_rule(true);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.has_pending_run(), "queued for the main loop");
    app.run_pending(|f| Ok(f()));
    let got = log.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    let line = &got[0];
    assert!(
        line.starts_with("run ") && line.contains("|-c|cat \"$1\"|hdir|"),
        "{line}"
    );
    let local = line.split('|').nth(4).unwrap().to_string();
    assert!(
        local.ends_with("/a.txt") && !local.starts_with("/srv"),
        "{local}"
    );
    assert!(line.contains(&format!(
        "@{}",
        Path::new(&local).parent().unwrap().display()
    )));
    assert!(
        !Path::new(&local).exists(),
        "temp copy removed after the run"
    );
    assert!(
        ups.lock().unwrap().is_empty(),
        "read-only use: never uploaded"
    );
    assert_eq!(app.status.as_deref(), Some("실행 완료: a.txt"));
}

#[test]
fn remote_enter_on_text_without_a_rule_opens_the_remote_viewer() {
    let (_t, mut app, f) = edit_env();
    serve_files(&f, "just text\n");
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.viewer.is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "no viewer");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    wait_viewer(&mut app);
    assert!(matches!(&app.viewer.as_ref().unwrap().content,
        viewer::Content::Text { lines, .. } if lines == &["just text"]));
    assert!(
        f.calls.lock().unwrap().iter().all(|a| a[0] != "scp"),
        "no download"
    );
}

#[test]
fn remote_enter_on_a_binary_file_opens_a_downloaded_copy_with_the_system_opener() {
    let (_t, mut app, f) = edit_env();
    let preview_bin = |a: &[String]| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(0, "4\n\0\0\0\0"))
    };
    let _ups = scp_hook(&f, "\0\0\0\0", out(0, ""));
    let scp_inner = f.hook.lock().unwrap().take().unwrap();
    script(&f, move |a| preview_bin(a).or_else(|| scp_inner(a)));
    let log = launch_log(&mut app);
    press(&mut app, KeyCode::Enter);
    let got = wait_log(&log, &mut app);
    assert!(
        got[0].starts_with(&format!("spawn {}|", assoc::system_opener())),
        "{got:?}"
    );
    let local = got[0]
        .split('|')
        .nth(1)
        .unwrap()
        .split(" @")
        .next()
        .unwrap();
    assert!(
        local.ends_with("/a.txt") && !local.starts_with("/srv"),
        "{local}"
    );
    assert!(
        Path::new(local).exists(),
        "a background opener may still be reading it"
    );
}

#[test]
fn remote_enter_on_a_special_file_reports_it() {
    let (_t, mut app, f) = edit_env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(crate::remote::PREVIEW_SPECIAL, ""))
    });
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.status.as_deref() != Some("특수 파일은 열 수 없음") {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{:?}",
            app.status
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn remote_open_with_menu_offers_rules_system_and_viewer() {
    let (_t, mut app, f) = edit_env();
    serve_files(&f, "menu text\n");
    let hook_inner = {
        let _ups = scp_hook(&f, "orig", out(0, ""));
        f.hook.lock().unwrap().take().unwrap()
    };
    let preview_answer = |a: &[String]| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("if [ -d "))
            .map(|_| out(0, "10\nmenu text\n"))
    };
    script(&f, move |a| preview_answer(a).or_else(|| hook_inner(a)));
    let log = launch_log(&mut app);
    app.settings.assoc = txt_rule(false);
    press_mods(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    let items = app.menu.as_ref().expect("menu").menu.items.clone();
    assert_eq!(items.last().unwrap(), "뷰어(F3)");
    assert!(items.len() >= 3, "{items:?}");
    // "cat {}" rule, foreground: downloaded copy, run suspended
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.has_pending_run());
    app.run_pending(|f| Ok(f()));
    assert!(log.lock().unwrap()[0].contains("cat \"$1\""));
    // viewer entry reads over ssh
    press_mods(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    for _ in 1..items.len() {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    wait_viewer(&mut app);
    assert!(app.viewer.is_some());
}

// ---- HDIR-41: remote command line ----

/// Launcher fake for command line runs: logs argv/cwd and the prompt.
struct ShellLog {
    log: Arc<Mutex<Vec<String>>>,
    code: i32,
}

impl crate::launcher::Launcher for ShellLog {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("command lines use run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn wait_key(&self) {}
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("shell {} @{}", join(argv), cwd.display()));
        Ok(self.code)
    }
    fn wait_key_after(&self, code: i32) {
        self.log.lock().unwrap().push(format!("prompt {code}"));
    }
}

fn shell_log(app: &mut App, code: i32) -> Arc<Mutex<Vec<String>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    app.launcher = Arc::new(ShellLog {
        log: Arc::clone(&log),
        code,
    });
    log
}

fn listings(f: &FakeSsh) -> usize {
    f.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|a| crate::testutil::remote_cmd(a))
        .filter(|c| c.contains("find "))
        .count()
}

#[test]
fn remote_command_runs_over_ssh_t_in_the_remote_cwd_then_prompts_and_reloads() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    let log = shell_log(&mut app, 7);
    let before = listings(&f);
    submit(&mut app, "ls -la \"it's\"");
    assert!(app.has_pending_shell(), "queued for the main loop");
    assert!(log.lock().unwrap().is_empty());
    app.run_shell(|f| Ok(f()));
    let t = app.panels[1].location.session().unwrap().target.clone();
    let want = crate::remote::remote_shell_argv(&t, b"/srv/data", "ls -la \"it's\"");
    let got = log.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![format!("shell {} @.", join(&want)), "prompt 7".to_string()]
    );
    assert!(
        crate::testutil::unwrap_login(&got[0])
            .contains("|-t|--|prod-web|cd -- '/srv/data' && {\nls -la \"it's\"\n}")
    );
    assert_eq!(app.status.as_deref(), Some("종료 코드 7: ls -la \"it's\""));
    wait_remote(&mut app);
    assert!(listings(&f) > before, "remote panels are reloaded");
    assert!(!app.has_pending_shell());
}

#[test]
fn remote_cd_is_resolved_on_the_server_without_leaving_the_tui() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.contains("&& cd -- "))
            .map(|c| {
                if c.contains("nope'") {
                    CmdOutput {
                        code: Some(1),
                        stdout: Vec::new(),
                        stderr: b"sh: cd: nope: No such file or directory\n".to_vec(),
                    }
                } else {
                    out(0, "/srv/data/sub\0")
                }
            })
    });
    connect_prod(&mut app);
    submit(&mut app, "cd sub");
    assert!(!app.has_pending_shell(), "cd never suspends");
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(names(&app, 1), vec!["..", "deep.txt"]);
    assert!(
        all_cmds(&f)
            .contains(&"cd -- '/srv/data' && cd -- './sub' && printf '%s\\0' \"$PWD\"".to_string())
    );
    // cd - returns, cd to a missing dir reports the server's reason
    submit(&mut app, "cd -");
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(
        app.panels[1].cwd,
        PathBuf::from("/srv/data/sub"),
        "scripted pwd"
    );
    submit(&mut app, "cd nope");
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("No such file"));
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
}

#[test]
fn tilde_on_a_remote_panel_goes_to_the_servers_home() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| c.starts_with("cd -- \"$HOME\""))
            .map(|_| out(0, "/srv/data/sub\0"))
    });
    connect_prod(&mut app);
    press(&mut app, KeyCode::Char('~'));
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert!(app.panels[1].location.is_remote());
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert!(all_cmds(&f).contains(&"cd -- \"$HOME\" && printf '%s\\0' \"$PWD\"".to_string()));
}

/// A server where `sub` is a folder and `sub/deep.txt` a file:
/// the folder lookup says "Not a directory" for anything else, the
/// file lookup answers like the real script.
fn script_goto(f: &FakeSsh, kind: &'static str) {
    script(f, move |a| {
        let c = crate::testutil::remote_cmd(a)?;
        if c.contains("&& cd -- './sub' &&") {
            Some(out(0, "/srv/data/sub\0"))
        } else if c.contains("&& cd -- ") && c.ends_with("\"$PWD\"") {
            Some(CmdOutput {
                code: Some(1),
                stdout: Vec::new(),
                stderr: b"sh: cd: Not a directory\n".to_vec(),
            })
        } else if c.contains("t=") && c.contains("printf") {
            // only the name as the server has it exists
            let exact = c.contains("{ t='sub/deep.txt'; ");
            Some(out(
                0,
                &match (kind, exact) {
                    ("f", true) => "f\0/srv/data/sub\0deep.txt\0".to_string(),
                    _ if c.contains("nope") => "m\0/srv/data/sub\0nope\0".to_string(),
                    _ => "m\0/srv/data/sub\0whatever\0".to_string(),
                },
            ))
        } else {
            None
        }
    });
}

fn ctrl_g(app: &mut App, text: &str) {
    press_mods(app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    type_str(app, text);
    press(app, KeyCode::Enter);
}

#[test]
fn ctrl_g_on_a_remote_folder_is_resolved_on_a_worker() {
    let (_t, mut app, f) = env();
    script_goto(&f, "f");
    connect_prod(&mut app);
    late_answers::hold_lookups(&mut app);
    ctrl_g(&mut app, "sub");
    assert!(app.task.is_some(), "the lookup runs on a worker");
    late_answers::run_held();
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert!(app.panels[1].location.is_remote());
    assert!(app.status.is_none(), "{:?}", app.status);
    assert!(
        app.panels[0].cwd != Path::new("/srv/data/sub"),
        "the other panel"
    );
}

#[test]
fn ctrl_g_on_a_remote_file_goes_to_its_folder_with_the_cursor_on_it() {
    let (_t, mut app, f) = env();
    script_goto(&f, "f");
    connect_prod(&mut app);
    // quotes and the odd name are the shell's problem, not the panel's
    ctrl_g(&mut app, "'sub/deep.txt' ");
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(app.panels[1].current().unwrap().name, "deep.txt");
    assert!(app.status.is_none(), "{:?}", app.status);
    let cmds = all_cmds(&f);
    assert!(
        cmds.iter().any(|c| c.contains("{ t='sub/deep.txt'; ")),
        "{cmds:?}"
    );
}

#[test]
fn ctrl_g_on_a_remote_missing_name_goes_to_its_folder_and_says_so() {
    let (_t, mut app, f) = env();
    script_goto(&f, "m");
    connect_prod(&mut app);
    ctrl_g(&mut app, "sub/nope");
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    let note = app.status.clone().unwrap_or_default();
    assert!(note.contains("없음") && note.contains("nope"), "{note}");
}

#[test]
fn ctrl_g_on_a_remote_dead_end_shows_the_servers_reason_and_stays() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        let c = crate::testutil::remote_cmd(a)?;
        c.contains("zzz").then(|| CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"sh: cd: zzz: No such file or directory\n".to_vec(),
        })
    });
    connect_prod(&mut app);
    ctrl_g(&mut app, "zzz/file");
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("No such file"));
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
}

#[test]
fn a_server_gets_the_typed_text_as_it_is_and_never_a_backslash_unescaped() {
    let (_t, mut app, f) = env();
    script(&f, |a| {
        let c = crate::testutil::remote_cmd(a)?;
        c.contains("&& cd -- ").then(|| CmdOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"sh: cd: x: No such file or directory\n".to_vec(),
        })
    });
    connect_prod(&mut app);
    ctrl_g(&mut app, "no/a\\ b");
    wait_idle(&mut app);
    let cmds = all_cmds(&f);
    assert!(
        cmds.iter().any(|c| c.contains("cd -- './no/a\\ b'")),
        "{cmds:?}"
    );
    assert!(!cmds.iter().any(|c| c.contains("no/a b")), "{cmds:?}");
}

#[test]
fn ctrl_g_to_the_folder_the_remote_panel_shows_keeps_the_cursor_and_the_selection() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    let (cursor, selected) = (app.panels[1].cursor, app.panels[1].selected.clone());
    assert!(!selected.is_empty());
    let listings = |f: &FakeSsh| all_cmds(f).iter().filter(|c| c.contains("find .")).count();
    let before = listings(&f);
    for typed in ["/srv/data", "."] {
        ctrl_g(&mut app, typed);
        wait_idle(&mut app);
        wait_remote(&mut app);
        assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"), "{typed}");
        assert_eq!(app.panels[1].cursor, cursor, "{typed}");
        assert_eq!(app.panels[1].selected, selected, "{typed}");
    }
    assert_eq!(listings(&f), before, "no reload");
}

#[test]
fn ctrl_g_on_a_dead_connection_does_not_start() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    app.panels[1].location.session().unwrap().set_alive(false);
    ctrl_g(&mut app, "sub");
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
    assert!(app.task.is_none());
}

#[test]
fn cd_to_a_remote_file_goes_to_its_folder_with_the_cursor_on_it() {
    let (_t, mut app, f) = env();
    script_goto(&f, "f");
    connect_prod(&mut app);
    submit(&mut app, "cd sub/deep.txt");
    assert!(!app.has_pending_shell(), "cd never suspends");
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
    assert_eq!(app.panels[1].current().unwrap().name, "deep.txt");
}

#[test]
fn cd_to_a_remote_missing_name_is_still_an_error() {
    let (_t, mut app, f) = env();
    script_goto(&f, "m");
    connect_prod(&mut app);
    submit(&mut app, "cd sub/nope");
    wait_idle(&mut app);
    assert!(app.status.as_deref().unwrap().contains("Not a directory"));
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
}

#[test]
fn remote_cd_variants_build_the_right_targets() {
    let (_t, mut app, f) = env();
    let is_cd = |c: &str| c.contains("&& cd -- ") || c.starts_with("cd -- \"$HOME\"");
    script(&f, move |a| {
        crate::testutil::remote_cmd(a)
            .filter(|c| is_cd(c))
            .map(|_| out(0, "/srv/data\0"))
    });
    connect_prod(&mut app);
    for line in ["cd", "cd ~", "cd ~/ab", "cd '/x y'", "cd .."] {
        submit(&mut app, line);
        wait_idle(&mut app);
        wait_remote(&mut app);
    }
    let cds: Vec<String> = all_cmds(&f).into_iter().filter(|c| is_cd(c)).collect();
    let tail = " && printf '%s\\0' \"$PWD\"";
    let pre = "cd -- '/srv/data' && cd -- ";
    assert_eq!(
        cds,
        vec![
            format!("cd -- \"$HOME\"{tail}"),
            format!("cd -- \"$HOME\"{tail}"),
            format!("cd -- \"$HOME\"'/ab'{tail}"),
            format!("{pre}'/x y'{tail}"),
            format!("{pre}'..'{tail}"),
        ]
    );
}

#[test]
fn complex_cd_lines_go_to_the_remote_shell() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    submit(&mut app, "cd sub && ls");
    assert!(app.has_pending_shell());
}

#[test]
fn remote_command_on_a_dead_connection_does_not_start() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    app.panels[1].location.session().unwrap().set_alive(false);
    submit(&mut app, "ls");
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
    assert!(!app.has_pending_shell());
    submit(&mut app, "cd sub");
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
}

#[test]
fn local_panels_still_run_commands_locally_with_the_shell() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Tab);
    submit(&mut app, "echo hi");
    assert!(app.has_pending_shell());
    let log = shell_log(&mut app, 0);
    app.run_shell(|f| Ok(f()));
    let got = log.lock().unwrap().clone();
    assert!(got[0].contains("|-c|echo hi @"), "{got:?}");
    assert!(!got[0].starts_with("shell ssh"), "{got:?}");
}

/// Answers for transfers: remote kind checks say "missing" unless
/// the path is in `there` (then a file), staging dirs are made, the
/// scan reports one small item without links, and a download writes
/// `new` into the local target dir.
fn remote_has(f: &FakeSsh, there: &'static [&'static str]) {
    remote_has_as(f, there, transfer::IS_OTHER);
}

/// `there` exist on the server as the kind `code` says.
fn remote_has_as(f: &FakeSsh, there: &'static [&'static str], code: i32) {
    script(f, move |a| {
        if a[0] == "pipe" {
            let (src, dst) = crate::testutil::pipe_ends(a);
            if !dst.starts_with("prod-web:") {
                let name = Path::new(&src).file_name().unwrap().to_owned();
                fs::write(Path::new(&dst).join(name), "new").unwrap();
            }
            return Some(out(0, ""));
        }
        let c = crate::testutil::remote_cmd(a)?;
        if c.ends_with("|| exit 46") {
            return Some(out(0, "")); // rename into place
        }
        if c.contains("| cksum") {
            return Some(out(0, "1 2\n"));
        }
        if c.contains("ls -dn --") {
            return Some(out(0, "0\n")); // no ACLs
        }
        if c.contains("then python3 -c '") {
            return Some(out(0, "0\n")); // no user.* xattrs
        }
        if c.contains("for f do printf .") {
            return Some(out(0, "1\n")); // the entry count
        }
        if let Some(rest) = c.strip_prefix("if [ -L '") {
            let path = rest.split_once('\'').unwrap().0;
            let hit = there.contains(&path);
            return Some(out(if hit { code } else { transfer::NOT_THERE }, ""));
        }
        if let Some(o) = crate::testutil::fake_mktemp(c) {
            return Some(o);
        }
        if let Some(o) = crate::testutil::fake_quarantine(c) {
            return Some(o);
        }
        if c.ends_with("&& stat -c %d:%i -- .") {
            return Some(out(0, "5:6\n"));
        }
        if c.contains(" || exit 1; c=$(pwd -P && echo x)") {
            return Some(out(0, "9:9\n9:1\n")); // destination parents
        }
        if c.contains(" || exit 1; f='") {
            return Some(out(0, "0")); // link re-check: none
        }
        if c.contains("; do k=$(du -sk") {
            return Some(out(0, "0\x00"));
        }
        None
    });
}

fn scps(f: &FakeSsh) -> Vec<(String, String)> {
    f.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a[0] == "pipe")
        .map(|a| crate::testutil::pipe_ends(a))
        .collect()
}

/// Cursor on `name` in the active panel.
fn cursor_to(app: &mut App, name: &str) {
    for _ in 0..20 {
        if name_at(app, app.active) == name {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("{name} not found");
}

#[test]
fn f5_on_a_remote_panel_downloads_into_the_local_panel() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    cursor_to(&mut app, "a.txt");
    press(&mut app, KeyCode::F(5));
    match app.dialog.as_ref().expect("target dialog") {
        (Dialog::Input { value, .. }, _) => {
            assert_eq!(*value, app.panels[0].cwd.to_string_lossy())
        }
        _ => panic!("not an input dialog"),
    }
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(app.status.as_deref(), Some("복사 완료: 1개"));
    let sent = scps(&f);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "prod-web:/srv/data/a.txt");
    let stage = Path::new(&sent[0].1);
    assert_eq!(stage.parent(), Some(app.panels[0].cwd.as_path()));
    assert!(
        stage
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".hdir-xfer.")
    );
    assert_eq!(fs::read(app.panels[0].cwd.join("a.txt")).unwrap(), b"new");
    assert!(!stage.exists(), "the stage is gone");
}

#[test]
fn f5_on_the_local_panel_uploads_into_the_remote_cwd() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(app.status.as_deref(), Some("복사 완료: 1개"));
    assert_eq!(
        scps(&f),
        vec![(
            app.panels[0]
                .cwd
                .join("f.txt")
                .to_string_lossy()
                .into_owned(),
            "prod-web:/srv/data/.hdir-xfer.ABC123".to_string()
        )]
    );
}

fn queue_upload_of_f_txt_behind_a_held_slot(app: &mut App) -> std::sync::mpsc::Sender<BgResult> {
    press(app, KeyCode::Tab);
    cursor_to(app, "f.txt");
    let (tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    press(app, KeyCode::F(5));
    press(app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 1, "{:?}", app.status);
    tx
}

fn a_failed_copy_from_prod(app: &mut App) {
    let id = app
        .queue
        .enqueue(
            crate::tasks::Meta {
                kind: crate::tasks::Kind::Copy,
                from: "a.txt".into(),
                to: "/tmp".into(),
                paths: vec![PathBuf::from("/srv/data/a.txt")],
                host: Some("prod".into()),
                ..Default::default()
            },
            Queued {
                what: What::Batches(Vec::new()),
                kind: JobKind::Copy,
                src_panel: 0,
                src_at: (None, PathBuf::new()),
            },
        )
        .id;
    app.queue.next_start();
    app.queue.finish(
        id,
        crate::tasks::State::Failed,
        Some("download failed".into()),
    );
}

#[test]
fn a_permanent_remote_delete_asks_again_after_a_failed_download_of_it() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    a_failed_copy_from_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    match &app.dialog.as_ref().expect("asks again").0 {
        Dialog::Choice {
            message, selected, ..
        } => {
            assert!(matches!(
                app.dialog,
                Some((_, PendingAction::RemoteDeleteAfterProblem { .. }))
            ));
            assert!(message.iter().any(|m| m.contains("#1")), "{message:?}");
            assert_eq!(*selected, 1, "Cancel by default");
        }
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "a bare Enter cancels");
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
    assert!(app.task.is_none());
}

#[test]
fn a_remote_delete_lists_every_earlier_job_on_what_it_removes() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    a_failed_copy_from_prod(&mut app); // #1
    a_failed_copy_from_prod(&mut app); // #2
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    let Some((Dialog::Choice { message, .. }, PendingAction::RemoteDeleteAfterProblem { .. })) =
        &app.dialog
    else {
        panic!("no second question: {:?}", app.dialog);
    };
    let text = message.join("\n");
    assert!(
        text.contains("작업 #2(") && text.contains("작업 #1("),
        "{text}"
    );
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
}

#[test]
fn a_remote_delete_asks_again_when_the_failed_job_used_another_name() {
    let (_t, mut app, f) = env();
    // the alias the server `prod` connects to, and where it leads
    app.ssh_hosts.push(SshHost {
        alias: "prod-web".into(),
        hostname: Some("10.0.0.5".into()),
        user: None,
        port: None,
        source: PathBuf::new(),
        line: 0,
    });
    connect_prod(&mut app);
    let id = app
        .queue
        .enqueue(
            crate::tasks::Meta {
                kind: crate::tasks::Kind::Copy,
                from: "a.txt".into(),
                paths: vec![PathBuf::from("/srv/data/a.txt")],
                host: Some("choi@10.0.0.5".into()),
                at: Some(("choi@10.0.0.5".into(), None)),
                ..Default::default()
            },
            Queued {
                what: What::Batches(Vec::new()),
                kind: JobKind::Copy,
                src_panel: 0,
                src_at: (None, PathBuf::new()),
            },
        )
        .id;
    app.queue.next_start();
    app.queue.finish(id, crate::tasks::State::Failed, None);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    assert!(
        matches!(
            app.dialog,
            Some((_, PendingAction::RemoteDeleteAfterProblem { .. }))
        ),
        "{:?} {:?}",
        app.dialog,
        app.status
    );
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
}

#[test]
fn a_download_remembers_the_ssh_destination_it_read_from() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    cursor_to(&mut app, "a.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    let j = app.queue.get(1).expect("queued");
    assert_eq!(j.meta.host.as_deref(), Some("prod"));
    assert_eq!(j.meta.at, Some(("prod-web".to_string(), None)));
}

#[test]
fn asked_again_about_a_remote_delete_no_single_key_deletes() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    a_failed_copy_from_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // a.txt
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    let (selected, message) = red_question(&app);
    assert_eq!(selected, 1, "Cancel is highlighted");
    // the first line wraps whole, no part of it is cut or dropped
    assert!(
        message[0].starts_with(&permanent_head(1)) && message[0].contains("#1"),
        "{message:?}"
    );
    assert_eq!(message[1..], ["a.txt"], "still says what goes");
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Choice { title, .. } => assert!(title.contains("prod"), "{title}"),
        d => panic!("{d:?}"),
    }
    assert!(
        message[0].contains("download failed") && message[0].contains("그래도"),
        "{message:?}"
    );
    for c in ['d', 'D', 'y'] {
        press(&mut app, KeyCode::Char(c));
        assert!(app.dialog.is_some(), "{c:?} answered it");
    }
    press(&mut app, KeyCode::Enter); // right after the `y`
    assert_eq!(red_question(&app).0, 0, "too soon: still asking");
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
    perm_delete::later(crate::dialog::SETTLE_MS);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert_eq!(
        cmds(&f).iter().filter(|c| c.contains("rm -rf --")).count(),
        1
    );
}

#[test]
fn a_download_that_fails_while_the_delete_dialog_is_open_is_noticed_at_enter() {
    let (_t, mut app, f) = env();
    connect_prod(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_some());
    a_failed_copy_from_prod(&mut app); // fails while the dialog is open
    answer_delete(&mut app);
    assert!(
        matches!(
            app.dialog,
            Some((_, PendingAction::RemoteDeleteAfterProblem { .. }))
        ),
        "{:?}",
        app.dialog
    );
    assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
}

#[test]
fn a_problem_on_another_host_or_this_computer_does_not_stop_a_remote_delete() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    let id = app
        .queue
        .enqueue(
            crate::tasks::Meta {
                kind: crate::tasks::Kind::Copy,
                paths: vec![PathBuf::from("/srv/data/a.txt")],
                host: None, // this computer, same spelling
                ..Default::default()
            },
            Queued {
                what: What::Batches(Vec::new()),
                kind: JobKind::Copy,
                src_panel: 0,
                src_at: (None, PathBuf::new()),
            },
        )
        .id;
    app.queue.next_start();
    app.queue.finish(id, crate::tasks::State::Failed, None);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    assert_eq!(app.status.as_deref(), Some("영구 삭제 중… (Esc 취소)"));
    wait_idle(&mut app);
}

#[test]
fn an_upload_skipped_without_asking_holds_the_delete_of_the_folder() {
    let (t, mut app, f) = env();
    remote_has_as(&f, &["/srv/data/adir"], transfer::IS_DIR);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "adir");
    let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter); // job 1: upload adir, waits
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter); // job 2: delete adir, waits
    assert_eq!(app.queue.waiting(), 2, "{:?}", app.status);
    drop(tx);
    wait_idle(&mut app);
    assert_eq!(
        app.queue.get(1).unwrap().state,
        crate::tasks::State::Partial,
        "skipped, not done"
    );
    assert_eq!(
        app.queue.get(2).unwrap().state,
        crate::tasks::State::Cancelled,
        "{:?}",
        app.queue.get(2).unwrap().note
    );
    assert!(t.path().join("adir/inner.txt").exists(), "never deleted");
}

#[test]
fn a_waiting_upload_fails_when_its_server_drops_and_never_runs_elsewhere() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
    // the connection drops while the job waits
    let session = app.panels[1].location.session().unwrap().clone();
    session.set_alive(false);
    app.tick();
    assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
    let note = app.queue.get(1).unwrap().note.clone().unwrap();
    assert!(note.contains("서버 연결이 끊겨"), "{note}");
    let b = app.fail_box.waiting().next().expect("a box");
    assert!(b.details.iter().any(|d| d.contains("f.txt")), "{b:?}");
    assert_eq!(app.queue.waiting(), 0);
    // even when the connection is back (the same session revived),
    // the failed job does not run
    session.set_alive(true);
    drop(tx);
    wait_idle(&mut app);
    assert!(scps(&f).is_empty(), "{:?}", scps(&f));
}

#[test]
fn a_delete_waiting_behind_a_dropped_upload_of_the_same_file_is_held() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
    // delete the same file (the cursor is on it): waits too
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 2);
    app.panels[1].location.session().unwrap().set_alive(false);
    app.tick();
    assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
    assert_eq!(
        app.queue.get(2).unwrap().state,
        crate::tasks::State::Cancelled
    );
    drop(tx);
    wait_idle(&mut app);
    assert!(app.panels[0].cwd.join("f.txt").exists(), "never deleted");
}

#[test]
fn a_waiting_upload_still_goes_to_its_own_host_after_the_panel_moved_on() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
    // the right panel leaves the server for a local folder
    let local = app.panels[0].cwd.clone();
    app.go_local_dir(1, local);
    wait_remote(&mut app);
    assert!(!app.panels[1].location.is_remote());
    drop(tx);
    wait_idle(&mut app);
    let sent = scps(&f);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.starts_with("prod-web:/srv/data/"), "{sent:?}");
}

#[test]
fn a_local_source_that_changed_while_the_upload_waited_is_not_sent() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
    let f_txt = app.panels[0].cwd.join("f.txt");
    fs::remove_file(&f_txt).unwrap();
    fs::create_dir(&f_txt).unwrap();
    drop(tx);
    wait_idle(&mut app);
    assert!(scps(&f).is_empty(), "{:?}", scps(&f));
    assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
    assert!(f_txt.is_dir());
}

#[test]
fn a_relative_target_starts_from_the_other_panel() {
    let (_t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(5));
    if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
        *value = "sub".into();
        *cursor = 3;
    }
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(scps(&f)[0].1, "prod-web:/srv/data/sub/.hdir-xfer.ABC123");
}

#[test]
fn mkdir_and_rename_prompts_are_dropped_when_the_panel_changed() {
    for key in [KeyCode::F(7), KeyCode::F(2)] {
        let (_t, mut app, f) = env();
        remote_has(&f, &[]);
        alt(&mut app, 1);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        cursor_to(&mut app, "f.txt");
        press(&mut app, key);
        assert!(app.dialog.is_some(), "{key:?}");
        wait_remote(&mut app);
        // (the connect does not take a panel under a window)
        assert!(!app.panels[0].location.is_remote());
        // the panel changes all the same, with no key
        let elsewhere = app.panels[0].cwd.join("bdir");
        app.go_local_dir(0, elsewhere);
        wait_remote(&mut app);
        type_str(&mut app, "x");
        press(&mut app, KeyCode::Enter);
        assert!(app.task.is_none(), "{key:?}: nothing runs on the server");
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("바뀌어")),
            "{key:?}: {:?}",
            app.status
        );
    }
}

#[test]
fn a_transfer_prompt_is_dropped_when_its_panels_changed_meanwhile() {
    let (t, mut app, f) = env();
    remote_has(&f, &[]);
    // the left panel starts connecting; F6 on a local file meanwhile
    alt(&mut app, 1);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(!app.panels[0].location.is_remote(), "still local");
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(6));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::Transfer { .. }))
    ));
    wait_remote(&mut app);
    assert!(!app.panels[0].location.is_remote(), "not under a window");
    // the panel changes all the same, with no key
    app.go_local_dir(0, t.path().join("bdir"));
    wait_remote(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_none(), "nothing runs on the new server");
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("바뀌어")),
        "{:?}",
        app.status
    );
    assert!(t.path().join("f.txt").exists());
    assert!(scps(&f).is_empty());
}

#[test]
fn f6_from_remote_deletes_the_source_after_the_download() {
    let (t, mut app, f) = env();
    remote_has(&f, &[]);
    connect_prod(&mut app);
    // An older local copy: the conflict is answered Overwrite.
    fs::write(t.path().join("a.txt"), "old").unwrap();
    cursor_to(&mut app, "a.txt");
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    // the local copy already exists: conflict → overwrite
    assert!(matches!(
        app.dialog,
        None | Some((_, PendingAction::Conflict))
    ));
    let start = Instant::now();
    while app.job.is_some() {
        if matches!(app.dialog, Some((_, PendingAction::Conflict))) {
            press(&mut app, KeyCode::Char('o')); // default is Skip; pick Overwrite
            press(&mut app, KeyCode::Enter);
        }
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        app.status.as_deref(),
        Some("이동 완료: 1개 · 덮어쓴 파일 1개는 되돌릴 수 없음")
    );
    assert_eq!(fs::read(t.path().join("a.txt")).unwrap(), b"new");
    let rm: Vec<String> = cmds(&f)
        .into_iter()
        .filter(|c| c.contains("rm -rf"))
        .collect();
    assert_eq!(rm.len(), 1, "{rm:?}");
}

#[test]
fn an_existing_remote_name_opens_the_conflict_dialog() {
    let (_t, mut app, f) = env();
    remote_has(&f, &["/srv/data/f.txt"]);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while !matches!(app.dialog, Some((_, PendingAction::Conflict))) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no conflict");
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Enter); // default: Skip
    wait_job(&mut app);
    assert!(scps(&f).is_empty());
    assert_eq!(app.status.as_deref(), Some("복사 완료: 0개, 건너뜀 1개"));
}

#[test]
fn a_transfer_on_a_dead_connection_is_refused_up_front() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    app.panels[1].location.session().unwrap().set_alive(false);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(5));
    assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
    assert!(app.dialog.is_none() && app.job.is_none());
}

#[test]
fn a_favorite_chosen_on_a_remote_panel_is_checked_off_the_ui_thread() {
    let (t, mut app, _f) = env();
    connect_prod(&mut app);
    assert_eq!(app.active, 1);
    let there = crate::platform::canonicalize(&t.path().join("adir")).unwrap();
    app.favorites = hot(vec![t.path().join("gone"), there.clone()]);
    app.cd_wait = Duration::ZERO;
    app.place_check = Arc::new(|dir| {
        std::thread::sleep(Duration::from_millis(30));
        std::fs::read_dir(dir).is_ok()
    });
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(
        app.panels[1].location.is_remote(),
        "not decided on the UI thread"
    );
    assert_eq!(
        app.status.as_deref(),
        Some(goto_glue::cd_waiting_note()),
        "the check runs on a worker"
    );
    let start = Instant::now();
    while app.place_wanted.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        app.status.as_deref().unwrap().contains("열 수 없음"),
        "{:?}",
        app.status
    );
    assert!(app.panels[1].location.is_remote(), "the panel stays");
    // a folder that exists but cannot be listed also keeps the panel
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = t.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&locked).is_err() {
            app.status = None;
            app.go_to_place(locked.clone());
            let start = Instant::now();
            while app.status.is_none() {
                assert!(start.elapsed() < Duration::from_secs(30));
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(
                app.panels[1].location.is_remote(),
                "locked: the panel stays"
            );
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    }
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.panels[1].location.is_remote() || app.panels[1].loading.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.panels[1].cwd, there);
}

#[test]
fn the_folder_jump_on_a_remote_panel_goes_to_the_local_folder_like_f11() {
    let (t, mut app, _f) = env();
    connect_prod(&mut app);
    assert_eq!(app.active, 1);
    let there = crate::platform::canonicalize(&t.path().join("adir")).unwrap();
    app.visits.visit(&t.path().join("gone"), 1_700_000_000);
    app.visits.visit(&there, 1_700_000_000);
    app.visits.visit(&there, 1_700_000_000);
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::ALT);
    assert!(app.dir_jump.is_some(), "it opens on a remote panel");
    // a folder that is not there: checked on a worker, the panel stays
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.panels[1].location.is_remote());
    let start = Instant::now();
    while app.status.is_none() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.panels[1].location.is_remote(), "the panel stays");
    // a folder that is: the panel leaves the server for it
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.panels[1].location.is_remote() || app.panels[1].loading.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.panels[1].cwd, there);
}

#[test]
fn a_remote_panel_is_not_counted_and_a_folder_chosen_from_it_is_counted_at_once() {
    let (t, mut app, _f) = env();
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    connect_prod(&mut app);
    let remote_cwd = app.panels[1].cwd.clone();
    app.tick();
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_100);
    app.tick();
    assert!(
        !app.visits.entries().iter().any(|e| e.path == remote_cwd),
        "a server's folder is never recorded"
    );
    let there = crate::platform::canonicalize(&t.path().join("adir")).unwrap();
    for _ in 0..3 {
        app.visits.visit(&there, 1_700_000_000);
    }
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    while app.panels[1].location.is_remote() || app.panels[1].loading.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    let n = app
        .visits
        .entries()
        .iter()
        .find(|e| e.path == there)
        .map(|e| e.count);
    assert_eq!(n, Some(4.0), "counted without the 3 second stay");
}

#[test]
fn a_pair_cannot_be_saved_from_a_remote_panel_but_replaces_it_when_chosen() {
    let (t, mut app, _f) = env();
    let (l, r) = (t.path().join("adir"), t.path().join("bdir"));
    let (l, r) = (
        crate::platform::canonicalize(&l).unwrap(),
        crate::platform::canonicalize(&r).unwrap(),
    );
    connect_prod(&mut app);
    assert!(app.panels[1].location.is_remote());
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Char('p'));
    assert!(app.favorites.is_empty());
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .contains("아직 지원하지 않음"),
        "{:?}",
        app.status
    );
    // choosing one leaves the server, like a plain favorite does
    app.favorites =
        crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::pair(&l, &r, None)]);
    press(&mut app, KeyCode::F(11));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    tick_until(&mut app, |a| {
        a.pair_wanted.is_none()
            && !a.panels[1].location.is_remote()
            && a.panels.iter().all(|p| p.loading.is_none())
    });
    assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
}

#[test]
fn a_pair_check_that_ends_after_a_connect_moves_nothing() {
    let (t, mut app, _f) = env();
    let (l, r) = (t.path().join("adir"), t.path().join("bdir"));
    app.favorites =
        crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::pair(&l, &r, None)]);
    let (open, _) = hold_checks(&mut app);
    app.go_to_entry(app.favorites.entries()[0].clone());
    connect_prod(&mut app);
    assert!(app.panels[1].location.is_remote());
    open();
    tick_until(&mut app, |a| a.pair_wanted.is_none());
    wait_remote(&mut app);
    assert!(app.panels[1].location.is_remote(), "the server stays");
    assert_ne!(app.panels[0].cwd, l);
}

#[test]
fn only_the_latest_pair_chosen_is_applied() {
    for first_late in [true, false] {
        let (t, mut app, _f) = env();
        let mk = |n: &str| {
            let d = t.path().join(n);
            fs::create_dir(&d).unwrap();
            crate::platform::canonicalize(&d).unwrap()
        };
        let (a1, a2, b1, b2) = (mk("a1"), mk("a2"), mk("b1"), mk("b2"));
        app.favorites = crate::places::Hotlist::from_entries(vec![
            crate::places::HotEntry::pair(&a1, &a2, None),
            crate::places::HotEntry::pair(&b1, &b2, None),
        ]);
        let (go, _) = held_checks(&mut app);
        app.go_to_entry(app.favorites.entries()[0].clone());
        app.go_to_entry(app.favorites.entries()[1].clone());
        let order = if first_late {
            ["b1", "b2", "a1", "a2"]
        } else {
            ["a1", "a2", "b1", "b2"]
        };
        for n in order {
            go(n);
        }
        tick_until(&mut app, |a| a.pair_wanted.is_none());
        tick_until(&mut app, |a| a.panels.iter().all(|p| p.loading.is_none()));
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&b1, &b2));
    }
}

/// A check that answers only when told to: `go(name)` lets the folder
/// `name` answer. Also: the folders asked about, in order.
fn held_checks(app: &mut App) -> (impl Fn(&str) + use<>, Arc<Mutex<Vec<String>>>) {
    let open = Arc::new((Mutex::new(Vec::<String>::new()), std::sync::Condvar::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (o, a) = (Arc::clone(&open), Arc::clone(&asked));
    app.cd_wait = Duration::ZERO;
    app.place_check = Arc::new(move |dir| {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        a.lock().unwrap().push(name.clone());
        let g = o.0.lock().unwrap();
        let limit = Duration::from_secs(60);
        drop(o.1.wait_timeout_while(g, limit, |v| !v.contains(&name)));
        true
    });
    let go = move |name: &str| {
        open.0.lock().unwrap().push(name.into());
        open.1.notify_all();
    };
    (go, asked)
}

/// Tick until `done`.
fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn only_the_latest_place_chosen_on_a_remote_panel_is_applied() {
    for first_late in [true, false] {
        let (t, mut app, _f) = env();
        connect_prod(&mut app);
        let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
        let (go, _) = held_checks(&mut app);
        app.go_to_place(t.path().join("adir"));
        app.go_to_place(b.clone());
        let order = if first_late {
            ["bdir", "adir"]
        } else {
            ["adir", "bdir"]
        };
        go(order[0]);
        tick_until(&mut app, |a| a.place_asked.len() == 1);
        assert_eq!(app.panels[1].location.is_remote(), !first_late);
        go(order[1]);
        tick_until(&mut app, |a| a.place_asked.is_empty());
        tick_until(&mut app, |a| {
            !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
        });
        assert_eq!(app.panels[1].cwd, b, "the second choice wins");
    }
}

#[test]
fn folders_that_do_not_answer_never_pile_up_checks() {
    let (t, mut app, _f) = env();
    connect_prod(&mut app);
    app.drive_slow_after = Duration::from_secs(600);
    let (go, asked) = held_checks(&mut app);
    let dead = |i: usize| t.path().join(format!("dead{i}"));
    for i in 0..PLACE_CHECKS + 3 {
        app.go_to_place(dead(i));
    }
    let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
    app.go_to_place(b.clone());
    assert_eq!(app.place_asked.len(), PLACE_CHECKS);
    assert!(app.status.as_deref().unwrap().contains("기다리는"));
    go("bdir");
    go("dead0"); // one answers: the latest choice takes its turn
    tick_until(&mut app, |a| {
        !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
    });
    assert_eq!(app.panels[1].cwd, b);
    assert_eq!(app.place_asked.len(), PLACE_CHECKS - 1);
    // each has its own thread: let them all have started
    tick_until(&mut app, |_| asked.lock().unwrap().len() > PLACE_CHECKS);
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), PLACE_CHECKS + 1, "{asked:?}");
    assert_eq!(app.status, None);
    for i in 1..PLACE_CHECKS {
        go(&format!("dead{i}"));
    }
    tick_until(&mut app, |a| a.place_asked.is_empty());
    assert_eq!(app.panels[1].cwd, b, "late answers change nothing");
}

#[test]
fn choosing_a_dead_folder_again_asks_about_it_once() {
    let (t, mut app, _f) = env();
    connect_prod(&mut app);
    let (go, asked) = held_checks(&mut app);
    for _ in 0..PLACE_CHECKS + 2 {
        app.go_to_place(t.path().join("dead"));
    }
    assert_eq!(app.place_asked.len(), 1);
    let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
    go("bdir");
    app.go_to_place(b.clone());
    tick_until(&mut app, |a| {
        !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
    });
    assert_eq!(app.panels[1].cwd, b, "a healthy one opens at once");
    go("dead");
    tick_until(&mut app, |a| a.place_asked.is_empty());
    assert_eq!(app.panels[1].cwd, b);
    assert_eq!(asked.lock().unwrap().len(), 2);
}

#[test]
fn a_choice_made_during_a_load_outlives_it() {
    let (t, mut app, _f) = env();
    connect_prod(&mut app);
    let (go, _) = held_checks(&mut app);
    let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
    let sub = app.panels[1].cwd.join("sub");
    let load = app.panels[1].begin_reload(u64::MAX, None);
    app.panels[1].loading = Some(LoadRequest {
        dir: sub.clone(),
        ..load
    });
    app.go_to_place(b.clone());
    app.panels[1].loading = None;
    app.panels[1].cwd = sub; // the load landed first
    go("bdir");
    tick_until(&mut app, |a| {
        !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
    });
    assert_eq!(app.panels[1].cwd, b);
}

#[test]
fn a_choice_is_void_once_the_panel_moved_on() {
    let (t, mut app, _f) = env();
    connect_prod(&mut app);
    app.drive_slow_after = Duration::from_secs(600);
    let (go, asked) = held_checks(&mut app);
    for i in 0..PLACE_CHECKS {
        app.go_to_place(t.path().join(format!("dead{i}")));
    }
    app.go_to_place(t.path().join("bdir"));
    app.panels[1].cwd = "/elsewhere".into();
    app.status = Some("copy failed".into());
    for i in 0..PLACE_CHECKS {
        go(&format!("dead{i}"));
    }
    tick_until(&mut app, |a| a.place_asked.is_empty());
    assert!(app.panels[1].location.is_remote());
    assert_eq!(app.place_wanted, None);
    assert!(!asked.lock().unwrap().contains(&"bdir".to_string()));
    assert_eq!(
        app.status.as_deref(),
        Some("copy failed"),
        "not ours to clear"
    );
}

#[test]
fn finding_files_on_a_remote_panel_asks_as_on_a_local_one() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
    assert!(matches!(app.dialog, Some((_, PendingAction::FindName))));
}

#[test]
fn each_panel_gets_its_server_theme() {
    let (_t, mut app, _f) = env();
    connect_prod(&mut app);
    assert_eq!(app.panel_theme(1).name, "mdir-red");
    assert_eq!(app.panel_theme(0).name, app.theme.name);
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    let red = crate::theme::builtin("mdir-red").unwrap();
    assert_eq!(buf[(75, 8)].bg, red.bg, "remote panel");
    assert_ne!(buf[(10, 8)].bg, red.bg, "local panel");
    assert_eq!(
        buf[(5, 2)].fg,
        red.border,
        "the frame lines follow the active remote panel"
    );
}

#[test]
fn remote_without_theme_rule_uses_the_os_default_or_global_when_same() {
    let (_t, mut app, _f) = env();
    app.settings.config.servers.clear();
    submit(&mut app, "ssh web:/srv/data");
    wait_remote(&mut app);
    // HDIR-546: Linux server with no server theme uses the Linux OS default
    assert_eq!(app.panel_theme(0).name, "night-owl");
    // `[theme] remote = "same"` restores the global theme
    app.settings.remote_theme = crate::theme::RemoteThemePolicy::all_same();
    app.apply_theme();
    assert_eq!(app.panel_theme(0).name, app.theme.name);
}

/// Records what the terminal was asked to run.
struct TermLog(Mutex<Vec<(Vec<String>, usize)>>);

impl crate::launcher::Launcher for TermLog {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudoedit uses run_shell_env")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudoedit owns the terminal")
    }
    fn wait_key(&self) {}
    fn run_shell_env(
        &self,
        argv: &[OsString],
        _: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        self.0.lock().unwrap().push((strs(argv), env.len()));
        Ok(0)
    }
}

pub(super) fn probe_answers(f: &FakeSsh, answer: &'static str) {
    script(f, move |a| {
        let c = crate::testutil::remote_cmd(a)?;
        (c.starts_with("f=") && c.contains("echo HDIR_ACCESS=N")).then(|| out(0, answer))
    });
}

#[test]
fn remote_f4_on_a_file_the_server_denies_asks_and_runs_sudoedit_on_ssh_t() {
    let (_t, mut app, f) = edit_env();
    probe_answers(&f, "HDIR_ACCESS=N\n");
    let term = Arc::new(TermLog(Mutex::new(Vec::new())));
    app.launcher = term.clone();
    press(&mut app, KeyCode::F(4));
    wait_idle(&mut app);
    assert!(app.pending_edit.is_none());
    assert!(
        f.calls.lock().unwrap().iter().all(|a| a[0] != "scp"),
        "nothing was downloaded"
    );
    let Some((
        Dialog::Choice {
            selected, message, ..
        },
        PendingAction::SudoEdit { path, session },
    )) = app.dialog.as_ref()
    else {
        panic!("{:?} {:?}", app.status, app.dialog.as_ref().map(|d| &d.1));
    };
    assert_eq!(*selected, 1, "Cancel");
    assert!(message.join(" ").contains("/srv/data/a.txt"), "full path");
    assert_eq!(path, &PathBuf::from("/srv/data/a.txt"));
    assert!(session.is_some());
    press(&mut app, KeyCode::Char('y'));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
    press(&mut app, KeyCode::Enter);
    assert!(app.has_pending_monitor());
    app.run_monitor(|go| Ok(go()));
    let log = term.0.lock().unwrap().clone();
    assert_eq!(log.len(), 1);
    let (argv, env) = &log[0];
    assert_eq!(argv[0], "ssh");
    assert!(argv.contains(&"-t".to_string()));
    let cmd = argv.last().unwrap();
    assert!(cmd.contains("sudoedit"), "{cmd}");
    assert!(
        !cmd.contains("SUDO_EDITOR") && !cmd.contains("vim"),
        "{cmd}"
    );
    assert_eq!(*env, 0, "the server's own editor settings count");
}

#[test]
fn a_banner_around_the_probe_answer_does_not_hide_it() {
    let (_t, mut app, f) = edit_env();
    probe_answers(&f, "Last login: today\nHDIR_ACCESS=N\nmotd\n");
    press(&mut app, KeyCode::F(4));
    wait_idle(&mut app);
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::SudoEdit { .. }))
    ));
}

/// The answer comes while the cursor is on another file: nothing
/// is asked and nothing is downloaded.
#[test]
fn a_probe_answer_for_a_file_the_cursor_left_is_dropped() {
    let (_t, mut app, f) = edit_env();
    probe_answers(&f, "HDIR_ACCESS=N\n");
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Down);
    wait_idle(&mut app);
    assert!(app.dialog.is_none() && app.pending_edit.is_none());
}

/// A question already open stays; the answer is told on the status line.
#[test]
fn a_probe_answer_does_not_replace_an_open_dialog() {
    let (_t, mut app, f) = edit_env();
    probe_answers(&f, "HDIR_ACCESS=N\n");
    press(&mut app, KeyCode::F(4));
    app.dialog = Some((
        Dialog::confirm("other", vec!["keep me".into()]),
        PendingAction::Notice,
    ));
    wait_idle(&mut app);
    let Some((Dialog::Confirm { title, .. }, PendingAction::Notice)) = &app.dialog else {
        panic!("replaced");
    };
    assert_eq!(title, "other");
    assert!(app.status.is_some());
}

#[test]
fn remote_f4_on_a_writable_file_still_downloads() {
    let (_t, mut app, f) = edit_env();
    scp_hook(&f, "orig", out(0, ""));
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.status.as_deref(), Some("접근 권한 확인 중…"));
    wait_idle(&mut app);
    assert!(app.dialog.is_none());
    assert!(f.calls.lock().unwrap().iter().any(|a| a[0] == "scp"));
    assert!(app.has_pending_edit());
    assert!(
        all_cmds(&f)
            .iter()
            .any(|c| c.starts_with("f=") && c.contains("echo HDIR_ACCESS=N")),
        "the server was asked"
    );
}

#[test]
fn exit_cwd_ignores_remote_panels() {
    let (_t, mut app, _f) = env();
    let local = app.panels[1].cwd.clone();
    app.set_mode(Mode::Dev);
    connect_prod(&mut app);
    assert_eq!(app.exit_cwd(), Some(local.as_path()));
    assert!(app.preview_target().is_none());
}

// ---- HDIR-568: what is done on a server is recorded ----

/// The journal of a config folder given to `app`, the newest first.
fn journal_of(app: &mut App, cfg: &TempDir) -> Vec<crate::journal::Entry> {
    wait_idle(app);
    wait_remote(app);
    assert!(app.flush_journal(Duration::from_secs(600)));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    crate::journal::read_report(cfg.path(), 30, now).entries
}

#[test]
fn journal_records_new_folder_new_file_rename_and_delete_on_a_server() {
    use crate::journal::Op;
    let (_t, mut app, _f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    connect_prod(&mut app);
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "새 it's");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    wait_remote(&mut app);
    app.panel_action(Action::NewFile);
    type_str(&mut app, "new file");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    wait_remote(&mut app);
    cursor_to(&mut app, "a.txt");
    rename_to(&mut app, "b.txt");
    wait_idle(&mut app);
    wait_remote(&mut app);
    cursor_to(&mut app, "a.txt");
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    perm_delete::later(crate::dialog::SETTLE_MS);
    press(&mut app, KeyCode::Enter);
    let got = journal_of(&mut app, &cfg);
    let ops: Vec<Op> = got.iter().map(|g| g.op).collect();
    assert_eq!(ops, [Op::Delete, Op::Rename, Op::NewFile, Op::Mkdir]);
    for entry in &got {
        let place = entry.src.as_ref().or(entry.dst.as_ref()).unwrap();
        assert_eq!(
            (place.kind.as_str(), place.host.as_deref()),
            ("remote", Some("prod"))
        );
        assert_eq!(place.dir.shown(), "/srv/data");
    }
    assert_eq!(got[0].items[0].name.shown(), "a.txt");
    assert_eq!(got[1].items[0].to.as_ref().unwrap().shown(), "b.txt");
    assert_eq!(got[3].items[0].name.shown(), "새 it's");
}

#[test]
fn journal_records_an_upload_with_where_it_went() {
    use crate::job::JobKind;
    let (t, mut app, _f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    connect_prod(&mut app);
    let session = app.panels[1].location.session().cloned().unwrap();
    let spec = crate::transfer::TransferSpec {
        kind: JobKind::Move,
        src: crate::transfer::Side::Local,
        src_dir: t.path().to_path_buf(),
        names: vec!["f.txt".into(), "adir".into()],
        dst: crate::transfer::Side::Remote(session),
        dest_dir: "/srv/data".into(),
        trash: Arc::new(FakeTrash::new()),
        rsync: Default::default(),
    };
    let expect = Vec::new();
    app.journal_job = App::journal_plan(7, &What::Transfer { spec, expect });
    let mut report = crate::fs_ops::OpReport::failed("boom");
    report.done_sources = vec![t.path().join("f.txt")];
    assert!(app.journal_job_end(7, &report, (0, 0), true).is_some());
    assert!(
        app.journal_job_end(7, &report, (0, 0), true).is_none(),
        "once"
    );
    let got = journal_of(&mut app, &cfg);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].op, crate::journal::Op::Move);
    let dst = got[0].dst.as_ref().unwrap();
    assert_eq!(
        (dst.host.as_deref(), dst.dir.shown().as_str()),
        (Some("prod"), "/srv/data")
    );
    let ok: Vec<bool> = got[0].items.iter().map(|i| i.ok()).collect();
    assert_eq!(ok, [true, false]);
    assert_eq!(got[0].items[1].reason.as_deref(), Some("boom"));
    assert!(got[0].items[0].ino.is_none(), "not looked at: it is there");
}

#[test]
fn journal_records_an_f5_upload_and_o_goes_to_the_panel_of_that_server() {
    let (_t, mut app, f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    remote_has(&f, &[]);
    connect_prod(&mut app);
    press(&mut app, KeyCode::Tab);
    cursor_to(&mut app, "f.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    let got = journal_of(&mut app, &cfg);
    assert_eq!(got.len(), 1, "{got:#?}");
    assert_eq!(got[0].op, crate::journal::Op::Copy);
    assert_eq!(got[0].items[0].name.shown(), "f.txt");
    assert!(got[0].items[0].ok());
    let (src, dst) = (got[0].src.as_ref().unwrap(), got[0].dst.as_ref().unwrap());
    assert_eq!((src.kind.as_str(), dst.kind.as_str()), ("local", "remote"));
    assert_eq!(dst.host.as_deref(), Some("prod"));
    assert_eq!(dst.dir.shown(), "/srv/data");

    assert_eq!(app.active, 0);
    app.panel_action(Action::Journal);
    tick_until(&mut app, |a| {
        a.journal_win.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    wait_remote(&mut app);
    assert!(app.journal_win.is_none(), "{:?}", app.status);
    assert_eq!(app.active, 1, "the panel that is on prod");
    assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
}

#[test]
fn journal_o_on_a_server_that_no_panel_has_says_where_it_is() {
    use crate::journal;
    let (_t, mut app, f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    let mut record = journal::Entry::new(journal::Op::Copy);
    record.dst = Some(journal::Place::new(Some("다른 서버"), Path::new("/srv")));
    record.items.push(journal::Item::new("a b.txt", None));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    journal::append(cfg.path(), &record, 30, now).unwrap();
    app.panel_action(Action::Journal);
    tick_until(&mut app, |a| {
        a.journal_win.as_ref().is_some_and(|p| !p.loading())
    });
    let before = cmds(&f).len();
    press(&mut app, KeyCode::Char('o'));
    assert!(app.journal_win.is_some());
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("다른 서버"), "{said}");
    assert_eq!(cmds(&f).len(), before, "nothing is sent");
}

#[cfg(unix)]
#[test]
fn journal_o_on_a_server_keeps_a_name_that_is_no_text() {
    use crate::journal;
    use std::os::unix::ffi::OsStrExt;
    let (_t, mut app, f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    connect_prod(&mut app);
    let raw = std::ffi::OsStr::from_bytes(b"a\xff");
    let mut record = journal::Entry::new(journal::Op::Copy);
    record.dst = Some(journal::Place::new(Some("prod"), Path::new("/srv/data")));
    record.items.push(journal::Item::new(raw, None));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    journal::append(cfg.path(), &record, 30, now).unwrap();
    app.panel_action(Action::Journal);
    tick_until(&mut app, |a| {
        a.journal_win.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    wait_remote(&mut app);
    let sent = all_cmds(&f).join("\n");
    assert!(!sent.contains('\u{fffd}'), "{sent}");
    assert_eq!(app.active_panel().cwd, PathBuf::from("/srv/data"));
}

#[test]
fn journal_o_on_a_local_record_from_a_server_panel_says_so() {
    use crate::journal;
    let (t, mut app, f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    connect_prod(&mut app);
    let mut record = journal::Entry::new(journal::Op::Copy);
    record.dst = Some(journal::Place::new(None, t.path()));
    record.items.push(journal::Item::new("f.txt", None));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    journal::append(cfg.path(), &record, 30, now).unwrap();
    assert!(app.panels[app.active].location.is_remote());
    app.panel_action(Action::Journal);
    tick_until(&mut app, |a| {
        a.journal_win.as_ref().is_some_and(|p| !p.loading())
    });
    let before = cmds(&f).len();
    press(&mut app, KeyCode::Char('o'));
    assert!(app.journal_win.is_some());
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("이 컴퓨터의 항목"), "{said}");
    assert_eq!(cmds(&f).len(), before);
}

#[test]
fn journal_a_delete_that_failed_on_a_server_may_be_partly_done() {
    let deleted = |code: Option<i32>, says: &'static str| {
        let (_t, mut app, f) = env();
        let cfg = tempfile::tempdir().unwrap();
        app.config_dir = Some(cfg.path().to_path_buf());
        script(&f, move |a| {
            let c = crate::testutil::remote_cmd(a)?;
            c.contains("rm -rf --").then(|| CmdOutput {
                code,
                stdout: Vec::new(),
                stderr: says.as_bytes().to_vec(),
            })
        });
        connect_prod(&mut app);
        for name in ["a.txt", "한글 b.txt"] {
            cursor_to(&mut app, name);
            press(&mut app, KeyCode::Char(' '));
        }
        press(&mut app, KeyCode::F(8));
        answer_delete(&mut app);
        wait_idle(&mut app);
        journal_of(&mut app, &cfg)
    };
    let denied = "rm: cannot remove 'x': Permission denied";
    // (one that takes too long: only the `ssh` here is ended, the server may
    // go on deleting)
    let late = crate::session::timeout_msg();
    for (code, says, reason) in [
        (Some(1), denied, denied),
        (None, late, late),
        (Some(255), "", crate::session::disconnected_msg()),
    ] {
        let got = deleted(code, says);
        assert_eq!(got.len(), 1, "{code:?} {got:?}");
        assert_eq!(got[0].items.len(), 2);
        for item in &got[0].items {
            assert_eq!(item.result, crate::journal::PARTIAL, "{item:?}");
            let why = item.reason.as_deref().unwrap_or_default();
            assert!(why.contains(reason), "{why}");
        }
    }
    // refused before anything went
    for code in [
        crate::remote::DELETE_PROTECTED,
        crate::remote::DELETE_NO_HOME,
        crate::remote::DELETE_NO_CWD,
    ] {
        assert_eq!(deleted(Some(code), ""), [], "{code}");
    }
}

#[test]
fn journal_o_on_a_folder_of_a_server_puts_the_cursor_on_it() {
    use crate::journal;
    let (_t, mut app, _f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    connect_prod(&mut app);
    let mut record = journal::Entry::new(journal::Op::Mkdir);
    record.dst = Some(journal::Place::new(Some("prod"), Path::new("/srv/data")));
    record.items.push(journal::Item::new("sub", None));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    journal::append(cfg.path(), &record, 30, now).unwrap();
    app.panel_action(Action::Journal);
    tick_until(&mut app, |a| {
        a.journal_win.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    wait_remote(&mut app);
    let panel = app.active_panel();
    assert_eq!(panel.cwd, PathBuf::from("/srv/data"));
    assert_eq!(panel.current().map(|e| e.name.as_str()), Some("sub"));
}

#[test]
fn journal_a_delete_on_a_server_still_running_as_hdir_ends_is_recorded() {
    let (_t, mut app, f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    script(&f, move |a| {
        let c = crate::testutil::remote_cmd(a)?;
        c.contains("rm -rf --").then(|| {
            let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(600));
            out(0, "")
        })
    });
    connect_prod(&mut app);
    for name in ["a.txt", "한글 b.txt"] {
        cursor_to(&mut app, name);
        press(&mut app, KeyCode::Char(' '));
    }
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    app.terminate();
    app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
    assert!(app.flush_journal(Duration::from_secs(600)));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    let got = crate::journal::read_report(cfg.path(), 30, now).entries;
    drop(release);
    assert_eq!(got.len(), 1, "{got:?}");
    let results: Vec<_> = got[0].items.iter().map(|i| i.result.as_str()).collect();
    assert_eq!(results, [crate::journal::PARTIAL; 2]);
}

/// `a.txt` and `한글 b.txt` are being deleted on the server, which does not
/// come to an end; the journal goes into the folder.
fn deleting_for_ever() -> (
    TempDir,
    App,
    Arc<FakeSsh>,
    TempDir,
    crate::testutil::FakeChild,
) {
    let (t, mut app, f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    let slow = crate::testutil::FakeStreamCmd::new();
    let child = slow.child();
    let started = slow.entered();
    *f.hangs.lock().unwrap() = Some(slow);
    connect_prod(&mut app);
    for name in ["a.txt", "한글 b.txt"] {
        cursor_to(&mut app, name);
        press(&mut app, KeyCode::Char(' '));
    }
    press(&mut app, KeyCode::F(8));
    answer_delete(&mut app);
    (started.recv_timeout(Duration::from_secs(20))).expect("no stream");
    (t, app, f, cfg, child)
}

#[test]
fn remote_delete_is_stopped_by_esc() {
    let (_t, mut app, _f, cfg, child) = deleting_for_ever();
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.status.as_deref(), Some("취소 중…"));
    child.wait_killed();
    wait_idle(&mut app);
    wait_remote(&mut app);
    let status = app.status.clone().unwrap_or_default();
    assert_eq!(
        status,
        "삭제를 취소함: 2개 중 0개 지움 · 지우던 2개는 일부나 전부가 지워졌을 수 있음"
    );
    assert!(app.dialog.is_none(), "a cancel is no failure");
    let got = journal_of(&mut app, &cfg);
    assert_eq!(got.len(), 1, "{got:?}");
    for i in &got[0].items {
        assert_eq!(i.result, crate::journal::PARTIAL, "{i:?}");
        assert_eq!(i.reason.as_deref(), Some("취소함"));
    }
}

#[test]
fn remote_delete_is_stopped_by_cancel_all_in_the_quit_window() {
    let (_t, mut app, _f, _cfg, child) = deleting_for_ever();
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(10));
    let shot = draw_text(&mut app, 100, 30);
    let row = shot.lines().find(|l| l.contains("원격 삭제"));
    let row = row.unwrap_or_else(|| panic!("no row: {shot}"));
    assert!(!row.contains("취소할 수 없음"), "{row}");
    assert!(!shot.contains("하나씩 취소할 수 없는"), "{shot}");
    assert!(shot.contains("닫고 Esc를 누르면 삭제만 멈춥니다"), "{shot}");
    press(&mut app, KeyCode::Char('x'));
    perm_delete::later(crate::dialog::SETTLE_MS);
    press(&mut app, KeyCode::Char('y'));
    perm_delete::later(crate::dialog::SETTLE_MS);
    press(&mut app, KeyCode::Enter);
    child.wait_killed();
    tick_until(&mut app, |a| !a.running);
}

/// hdir ends by force: the delete gets half of the time to end by itself, and
/// is then stopped, so that what became of it is known.
#[test]
fn remote_delete_is_stopped_as_hdir_ends() {
    let (_t, mut app, _f, cfg, child) = deleting_for_ever();
    app.terminate();
    app.quit_jobs(Duration::from_secs(2), &mut Vec::new());
    child.wait_killed();
    let got = journal_of(&mut app, &cfg);
    assert_eq!(got.len(), 1, "{got:?}");
    let results: Vec<_> = got[0].items.iter().map(|i| i.result.as_str()).collect();
    assert_eq!(results, [crate::journal::PARTIAL; 2]);
}

/// A download counts the items it was given, not the files they hold: such
/// numbers must not stand for a folder's, as undo would trust them.
#[test]
fn journal_records_no_folder_counts_for_a_download() {
    use crate::job::JobKind;
    let (t, mut app, _f) = env();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    connect_prod(&mut app);
    let session = app.panels[1].location.session().cloned().unwrap();
    fs::create_dir(t.path().join("받은 폴더")).unwrap();
    let spec = crate::transfer::TransferSpec {
        kind: JobKind::Copy,
        src: crate::transfer::Side::Remote(session),
        src_dir: "/srv/data".into(),
        names: vec!["받은 폴더".into()],
        dst: crate::transfer::Side::Local,
        dest_dir: t.path().to_path_buf(),
        trash: Arc::new(FakeTrash::new()),
        rsync: Default::default(),
    };
    let expect = Vec::new();
    app.journal_job = App::journal_plan(7, &What::Transfer { spec, expect });
    let mut report = crate::fs_ops::OpReport::failed("");
    report.outcome = crate::fs_ops::OpOutcome::Done;
    report.done_sources = vec![Path::new("/srv/data").join("받은 폴더")];
    // as the transfer notes what landed
    report.marks.note(&t.path().join("받은 폴더"));
    assert!(app.journal_job_end(7, &report, (1, 10), false).is_some());
    let got = journal_of(&mut app, &cfg);
    let item = &got[0].items[0];
    assert!(item.ino.is_some(), "the copy here was looked at");
    assert_eq!((item.files, item.bytes), (None, None));
}
