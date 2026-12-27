//! The Services pane in the app (HDIR-198): opening it, the list, the scope,
//! the actions with their questions, the journal inside the window and
//! `sudo` on the terminal. systemd itself is never run: a test build starts
//! with a transport that has none, and these tests put fakes in its place.

use super::*;
use crate::follow_src::State as FollowState;
use crate::launcher::Launcher;
use crate::services::{Op, Scope};
use crate::services_run::fake::Fake as FakeSystemd;
use crate::testutil::{FakeCmd, FakeStreamCmd, fail, ok, session};
use std::sync::Mutex;

/// foo (failed), ssh (running).
fn sample() -> String {
    [
        "ssh.service loaded active running OpenBSD Secure Shell server",
        "● foo.service loaded failed failed Foo daemon",
    ]
    .join("\n")
        + "\n"
}

fn later(app: &mut App) {
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    MS.with(|m| m.set(m.get() + 1000));
}

fn wait_for(app: &mut App, what: &str, ok: impl Fn(&mut App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn screen_has(app: &mut App, text: &str) -> bool {
    screen(app, 120, 20).contains(text)
}

/// An app whose systemd is `fake`, with the pane open and its list in.
fn open_with(fake: &Arc<FakeSystemd>) -> (TempDir, App) {
    let (t, mut app, _f) = fixture_trash();
    app.services_local = Some(fake.clone());
    app.panel_action(Action::Services);
    wait_for(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    (t, app)
}

fn env() -> (Arc<FakeSystemd>, TempDir, App) {
    let fake = FakeSystemd::listing(&sample());
    let (t, app) = open_with(&fake);
    (fake, t, app)
}

/// The red question answered "yes" (Left to the first button).
fn confirm(app: &mut App) {
    later(app);
    press(app, KeyCode::Left);
    later(app);
    press(app, KeyCode::Enter);
}

fn v(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

// ---- opening

#[test]
fn a_test_build_has_no_systemd_unless_a_test_brings_one() {
    let (_t, app, _f) = fixture_trash();
    assert!(app.services_local.is_some(), "never the real CLI in a test");
}

#[test]
fn the_action_the_leader_menu_and_the_palette_open_the_pane_and_close_it() {
    let fake = FakeSystemd::listing(&sample());
    let (_t, mut app, _f) = fixture_trash();
    app.services_local = Some(fake.clone());
    // leader: \ x u
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('u'));
    let p = app.services.as_ref().expect("opened");
    assert_eq!(p.scope(), Scope::System);
    assert!(app.monitor.is_none() && app.du.is_none() && app.follow.is_none());
    // the same action closes it
    app.panel_action(Action::Services);
    assert!(app.services.is_none());
    app.panel_action(Action::Services);
    press(&mut app, KeyCode::Esc);
    assert!(app.services.is_none() && app.running, "Esc closes it");
    // the palette lists it and by its name
    assert_eq!(
        crate::palette::offer(Action::Services),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::Services));
    assert_eq!(Action::from_name("services"), Some(Action::Services));
    assert_eq!(Action::Services.name(), "services");
}

#[test]
fn it_shares_the_place_with_the_other_panes_both_ways() {
    let (_f, _t, mut app) = env();
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.services.is_none());
    app.panel_action(Action::Services);
    assert!(app.services.is_some() && app.monitor.is_none());
    app.panel_action(Action::DiskUsage);
    assert!(app.du.is_some() && app.services.is_none());
    app.panel_action(Action::Services);
    assert!(app.services.is_some() && app.du.is_none());
    // docker and services replace each other
    app.panel_action(Action::Docker);
    assert!(app.docker.is_some() && app.services.is_none());
    app.panel_action(Action::Services);
    assert!(app.services.is_some() && app.docker.is_none());
}

#[test]
fn the_list_appears_with_the_failed_one_first_and_fits_a_narrow_window() {
    let (_f, _t, mut app) = env();
    let s = screen(&mut app, 200, 20);
    assert!(s.contains("Services"), "{s}");
    assert!(
        s.contains("ssh.service") && s.contains("OpenBSD Secure Shell server"),
        "{s}"
    );
    assert!(s.contains("failed/failed"), "{s}");
    let foo = s.lines().position(|l| l.contains("foo.service")).unwrap();
    let ssh = s.lines().position(|l| l.contains("ssh.service")).unwrap();
    assert!(foo < ssh, "{s}");
    // too narrow for two halves: full screen, and 80 columns shows it all
    for w in [80, 50] {
        let narrow = screen(&mut app, w, 12);
        assert!(
            narrow.contains("ssh.service") && narrow.contains("foo.service"),
            "{narrow}"
        );
    }
}

#[test]
fn without_systemd_the_pane_says_so_and_nothing_crashes() {
    // a test build's own transport: no systemd at all
    let (_t, mut app, _f) = fixture_trash();
    app.panel_action(Action::Services);
    wait_for(&mut app, "the answer", |a| {
        a.services.as_ref().is_some_and(|p| p.error().is_some())
    });
    let s = screen(&mut app, 100, 12);
    assert!(s.contains("systemctl"), "{s}");
    // the keys do nothing harmful with no rows
    for k in [KeyCode::Enter, KeyCode::F(2), KeyCode::F(4), KeyCode::F(5)] {
        press(&mut app, k);
    }
    assert!(app.dialog.is_none() && app.pending_monitor_is_none() && app.follow.is_none());
}

#[test]
fn the_config_scope_is_where_the_pane_opens() {
    let (_t, mut app) = configured("[services]\nscope = \"user\"\n", Some("truecolor"));
    let fake = FakeSystemd::listing(&sample());
    app.services_local = Some(fake.clone());
    app.panel_action(Action::Services);
    assert_eq!(app.services.as_ref().unwrap().scope(), Scope::User);
    wait_for(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    assert_eq!(fake.list_argvs()[0][1], "--user");
}

// ---- the scope

#[test]
fn f6_switches_to_the_users_units_and_back() {
    let fake = FakeSystemd::new(|a| {
        if a.contains(&"--user".to_string()) {
            ok("mine.service loaded active running Mine\n")
        } else {
            ok(&sample())
        }
    });
    let (_t, mut app) = open_with(&fake);
    assert!(screen_has(&mut app, "ssh.service"));
    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "the user list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    let s = screen(&mut app, 200, 20);
    assert!(
        s.contains("mine.service") && !s.contains("ssh.service"),
        "{s}"
    );
    assert!(
        s.contains(&format!("Services ({})", Scope::User.label())),
        "the title: {s}"
    );
    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "the system list", |a| {
        screen_has(a, "ssh.service")
    });
}

// ---- start, stop, restart

#[test]
fn stop_asks_first_and_a_bare_enter_runs_nothing() {
    let (fake, _t, mut app) = env();
    press(&mut app, KeyCode::Down); // ssh, running
    press(&mut app, KeyCode::F(4));
    assert!(
        matches!(
            &app.dialog,
            Some((
                Dialog::Choice {
                    danger: true,
                    selected: 1,
                    ..
                },
                PendingAction::ServiceOp {
                    op: Op::Stop,
                    scope: Scope::System,
                    ..
                }
            ))
        ),
        "the red two-button question with Cancel chosen: {:?}",
        app.dialog
    );
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(!app.services.as_ref().unwrap().busy());
    assert!(fake.actions().is_empty(), "nothing ran");
}

#[test]
fn the_question_names_the_unit_the_host_and_the_way_it_runs() {
    let fake = FakeSystemd::listing(&sample()).on_host("prod");
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::F(5));
    let Some((Dialog::Choice { message, .. }, _)) = &app.dialog else {
        panic!("{:?}", app.dialog);
    };
    let text = message.join("\n");
    assert!(
        text.contains("foo.service @prod") && text.contains("Foo daemon"),
        "{text}"
    );
    assert!(text.contains("sudo"), "a system unit says so: {text}");
}

#[test]
fn confirming_a_restart_in_user_scope_runs_it_on_the_worker_with_the_unit_after_a_double_dash() {
    let (fake, _t, mut app) = env();
    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "the user list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    let before = fake.list_calls();
    press(&mut app, KeyCode::F(5));
    assert!(matches!(
        &app.dialog,
        Some((
            _,
            PendingAction::ServiceOp {
                op: Op::Restart,
                scope: Scope::User,
                ..
            }
        ))
    ));
    confirm(&mut app);
    assert!(app.dialog.is_none());
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![v(&["systemctl", "--user", "restart", "--", "foo.service"])]
    );
    assert!(
        app.status.as_deref().unwrap().contains("foo.service"),
        "{:?}",
        app.status
    );
    assert!(app.pending_monitor_is_none(), "no terminal for a user unit");
    // the list is asked again at once, not at the next 3 s
    wait_for(&mut app, "the list again", |_| fake.list_calls() > before);
}

#[test]
fn a_system_unit_as_root_runs_on_the_worker_too() {
    let fake = FakeSystemd::listing(&sample()).as_root(Some(true));
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![v(&["systemctl", "restart", "--", "foo.service"])]
    );
    assert!(app.pending_monitor_is_none());
    assert!(fake.ttys.lock().unwrap().is_empty());
}

#[test]
fn a_failure_of_systemctl_shows_its_first_line() {
    let fake = FakeSystemd::new(|a| {
        if a.iter().any(|w| w == "list-units") {
            ok(&sample())
        } else {
            fail(1, "Failed to restart foo.service: Access denied\nsecond\n")
        }
    })
    .as_root(Some(true));
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    assert_eq!(
        app.status.as_deref(),
        Some("Failed to restart foo.service: Access denied")
    );
}

#[test]
fn start_asks_without_red_and_enter_takes_the_first_button() {
    let (fake, _t, mut app) = env();
    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "the user list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::F(2)); // foo, failed: it can be started
    assert!(matches!(
        &app.dialog,
        Some((_, PendingAction::ServiceOp { op: Op::Start, .. }))
    ));
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "start", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![v(&["systemctl", "--user", "start", "--", "foo.service"])]
    );
}

#[test]
fn a_hostile_unit_description_is_made_safe_in_the_question() {
    let fake = FakeSystemd::listing("x.service loaded failed failed bad\u{1b}[2Jtext\n");
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::F(5));
    let Some((Dialog::Choice { message, .. }, _)) = &app.dialog else {
        panic!("{:?}", app.dialog);
    };
    assert!(message.iter().all(|l| !l.contains('\u{1b}')), "{message:?}");
}

// ---- sudo on the terminal

struct Term {
    log: Mutex<Vec<String>>,
    result: Mutex<Result<i32, String>>,
}

impl Launcher for Term {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!()
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!()
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("wait_key".into());
    }
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        let a = crate::testutil::strs(argv);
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

fn run_terminal(app: &mut App, term: &Arc<Term>) -> Vec<String> {
    let t2 = Arc::clone(term);
    app.run_monitor(move |go| {
        t2.log.lock().unwrap().push("suspend".into());
        let r = go();
        t2.log.lock().unwrap().push("resume".into());
        Ok(r)
    });
    term.log.lock().unwrap().clone()
}

fn term() -> Arc<Term> {
    Arc::new(Term {
        log: Mutex::new(Vec::new()),
        result: Mutex::new(Ok(0)),
    })
}

#[test]
fn a_system_unit_without_root_runs_sudo_systemctl_on_the_terminal_and_the_list_is_asked_after() {
    let (fake, _t, mut app) = env();
    let term = term();
    app.launcher = term.clone();
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "queued for the terminal", |a| {
        a.has_pending_monitor()
    });
    assert!(
        term.log.lock().unwrap().is_empty(),
        "nothing runs before the suspend"
    );
    assert!(fake.actions().is_empty(), "the worker ran nothing");
    let before = fake.list_calls();
    let log = run_terminal(&mut app, &term);
    assert_eq!(
        fake.ttys.lock().unwrap().clone(),
        vec![v(&["sudo", "systemctl", "restart", "--", "foo.service"])]
    );
    assert_eq!(
        log,
        vec![
            "suspend".to_string(),
            format!(
                "shell fake-tty|sudo|systemctl|restart|--|foo.service @{}",
                // the home: focus may have moved to a server's panel
                std::env::home_dir()
                    .unwrap_or_else(|| PathBuf::from("/"))
                    .display()
            ),
            "resume".to_string()
        ]
    );
    let status = app.status.clone().unwrap();
    assert!(
        status.contains("foo.service") && status.contains("sudo"),
        "{status}"
    );
    assert!(app.services.is_some(), "the pane is still there");
    // the list is asked again once the terminal job is over
    wait_for(&mut app, "the list again", |_| fake.list_calls() > before);
}

#[test]
fn a_failing_sudo_reports_its_exit_code() {
    let (_f, _t, mut app) = env();
    let term = term();
    app.launcher = term.clone();
    *term.result.lock().unwrap() = Ok(1);
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "queued", |a| a.has_pending_monitor());
    run_terminal(&mut app, &term);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains('1')),
        "{:?}",
        app.status
    );
}

// ---- the journal

#[test]
fn enter_opens_the_journal_inside_the_window_and_it_follows() {
    let (fake, _t, mut app) = env();
    let child = fake.streams.child();
    press(&mut app, KeyCode::Down); // ssh
    press(&mut app, KeyCode::Enter);
    assert!(app.follow.is_none(), "not beside the panel");
    let f = app.tool_log().expect("the log in the window");
    assert!(
        f.path.to_string_lossy().contains("ssh.service"),
        "{:?}",
        f.path
    );
    assert!(app.services.is_some(), "the pane waits behind it");
    wait_for(&mut app, "the stream", |_| {
        !fake.streams.argvs.lock().unwrap().is_empty()
    });
    assert_eq!(
        fake.streams.argvs.lock().unwrap()[0],
        v(&[
            "journalctl",
            "-f",
            "-n",
            "500",
            "--no-pager",
            "-o",
            "short-iso",
            "-u",
            "ssh.service"
        ])
    );
    child.stdout("첫 줄\nsecond line\n".as_bytes());
    wait_for(&mut app, "the text", |a| {
        a.tool_log()
            .is_some_and(|f| f.state == FollowState::Following)
            && screen_has(a, "second line")
    });
    // Esc closes the journal and the list is back
    press(&mut app, KeyCode::Esc);
    assert!(app.tool_log().is_none());
    let s = screen(&mut app, 200, 20);
    assert!(s.contains("OpenBSD Secure Shell server"), "{s}");
    child.wait_killed();
}

#[test]
fn the_journal_of_a_user_unit_follows_the_user_unit() {
    let (fake, _t, mut app) = env();
    let _child = fake.streams.child();
    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "the user list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the stream", |_| {
        !fake.streams.argvs.lock().unwrap().is_empty()
    });
    let argv = fake.streams.argvs.lock().unwrap()[0].clone();
    assert_eq!(argv[argv.len() - 2..], v(&["--user-unit", "foo.service"]));
}

#[test]
fn another_pane_replaces_the_hidden_services_pane() {
    let (fake, _t, mut app) = env();
    let _child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    assert!(app.tool_log().is_some() && app.follow.is_none());
    // (the logs keep every key: only the action gets another pane up)
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.services.is_none() && app.follow.is_none());
    // the action while the journal shows closes both
    let (fake, _t, mut app) = env();
    let _child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    app.panel_action(Action::Services);
    assert!(app.services.is_none() && app.follow.is_none());
}

#[test]
fn the_list_is_not_asked_while_the_journal_hides_the_pane_and_is_again_after() {
    let (fake, _t, mut app) = env();
    let child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    assert!(app.tool_log().is_some());
    // the pane saw the log on the next tick
    app.tick();
    std::thread::sleep(Duration::from_millis(100));
    app.tick();
    let n = fake.list_calls();
    app.services.as_mut().unwrap().refresh_for_test();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(fake.list_calls(), n, "paused: not even a refresh asks");
    press(&mut app, KeyCode::Esc);
    app.tick();
    wait_for(&mut app, "asks again", |_| fake.list_calls() > n);
    drop(child);
}

// ---- a server

fn server_cmd() -> Arc<FakeCmd> {
    let list = sample();
    FakeCmd::new(move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if cmd.contains("'list-units'") {
            ok(&list)
        } else if cmd.contains("'id' '-u'") {
            ok("1000\n")
        } else {
            ok("done\n")
        }
    })
}

fn remote_app(cmd: &Arc<FakeCmd>) -> (TempDir, App) {
    let (t, mut app, _f) = fixture_trash();
    app.panels[0].location = Location::Remote(session(Arc::clone(cmd)));
    app.panels[0].cwd = PathBuf::from("/srv/my app");
    (t, app)
}

#[test]
fn on_a_server_panel_the_list_and_the_user_actions_go_through_its_session() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Services);
    assert_eq!(
        app.services.as_ref().unwrap().host().as_deref(),
        Some("prod")
    );
    wait_for(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    let s = screen(&mut app, 120, 20);
    assert!(s.contains("foo.service") && s.contains("prod"), "{s}");
    let sent = cmd.remote_cmds();
    assert!(sent[0].contains("command -v 'systemctl'"), "{sent:?}");
    assert!(
        sent[0].contains("'systemctl' 'list-units' '--type=service'"),
        "{sent:?}"
    );
    // the user's units: a restart over the session
    press(&mut app, KeyCode::F(6));
    wait_for(&mut app, "the user list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    let sent = cmd.remote_cmds();
    assert!(
        sent.iter()
            .any(|c| c.contains("'systemctl' '--user' 'restart' '--' 'foo.service'")),
        "{sent:?}"
    );
    // nothing ran on this computer
    assert!(app.services_local.is_some());
}

#[test]
fn on_a_server_without_root_sudo_runs_over_ssh_t_and_the_journal_is_a_stream() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Services);
    wait_for(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    let term = term();
    app.launcher = term.clone();
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "queued", |a| a.has_pending_monitor());
    let log = run_terminal(&mut app, &term);
    let shell = &log[1];
    assert!(shell.starts_with("shell ssh|"), "{shell}");
    assert!(shell.contains("|-t|"), "{shell}");
    assert!(shell.contains("cd -- '/srv/my app'"), "{shell}");
    assert!(
        shell.contains("exec 'sudo' 'systemctl' 'restart' '--' 'foo.service'"),
        "{shell}"
    );
    assert!(shell.ends_with("@."), "no local folder: {shell}");
    assert!(
        cmd.remote_cmds().iter().any(|c| c.contains("'id' '-u'")),
        "the server was asked who it is"
    );
    // the journal: a long-lived child on the same session
    let streams = FakeStreamCmd::new();
    *streams.run_out.lock().unwrap() = sample().into_bytes();
    let child = streams.child();
    let (_t, mut app, _f) = fixture_trash();
    app.panels[0].location = Location::Remote(streams.session());
    app.panel_action(Action::Services);
    wait_for(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the stream", |_| {
        !streams.remote_cmds().is_empty()
    });
    let sent = streams.remote_cmds();
    assert!(
        sent[0].contains("'journalctl' '-f' '-n' '500'") && sent[0].contains("'-u' 'foo.service'"),
        "{sent:?}"
    );
    assert!(sent[0].contains("while read -r x <&3"), "{sent:?}");
    child.stdout(b"remote line\n");
    wait_for(&mut app, "the text", |a| screen_has(a, "remote line"));
    drop(app);
    child.wait_killed();
}

#[test]
fn a_server_that_is_root_runs_system_units_on_the_worker() {
    let list = sample();
    let cmd = FakeCmd::new(move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if cmd.contains("'list-units'") {
            ok(&list)
        } else if cmd.contains("'id' '-u'") {
            ok("0\n")
        } else {
            ok("")
        }
    });
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Services);
    wait_for(&mut app, "the list", |a| {
        a.services.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    assert!(app.pending_monitor_is_none());
    let sent = cmd.remote_cmds();
    assert!(
        sent.iter()
            .any(|c| c.contains("'systemctl' 'restart' '--' 'foo.service'")),
        "{sent:?}"
    );
}

#[test]
fn a_server_without_systemd_says_so_in_the_pane() {
    let cmd = FakeCmd::new(|_| fail(127, "hdir: systemctl not found\n"));
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Services);
    wait_for(&mut app, "the answer", |a| {
        a.services.as_ref().is_some_and(|p| p.error().is_some())
    });
    let s = screen(&mut app, 120, 12);
    assert!(s.contains("systemctl"), "{s}");
}

#[test]
fn a_dead_server_session_does_not_open_the_pane() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    if let Location::Remote(s) = &app.panels[0].location {
        s.set_alive(false);
    }
    app.panel_action(Action::Services);
    assert!(app.services.is_none());
    assert!(app.status.is_some());
    assert!(cmd.remote_cmds().is_empty());
}

// ---- failures get a box

#[test]
fn a_failed_start_stop_or_restart_opens_the_box_over_a_full_screen_pane() {
    for op in [Op::Start, Op::Stop, Op::Restart] {
        let fake = FakeSystemd::new(|a| {
            if a.iter().any(|w| w == "list-units") {
                ok(&sample())
            } else {
                fail(1, "boom: unit is masked")
            }
        });
        let (_t, mut app) = open_with(&fake);
        app.run_services_op(op, Scope::User, "ssh.service");
        wait_for(&mut app, "the answer", |a| !a.fail_box.is_empty());
        // too narrow for two halves: the pane has the whole screen
        let shown = screen(&mut app, 60, 20);
        assert!(shown.contains("boom: unit is masked"), "{shown}");
    }
}

#[test]
fn sudo_that_failed_opens_the_box_and_one_broken_off_does_not() {
    for (code, boxed) in [(0, false), (1, true), (-1, false), (130, false)] {
        let (_t, mut app, _f) = fixture_trash();
        app.launcher = Arc::new(Sudo(code));
        app.pending_monitor = Some(MonitorJob {
            argv: vec!["sudo".into()],
            cwd: PathBuf::from("."),
            label: "ssh.service".into(),
            done: Some("done".into()),
            action: true,
            ..Default::default()
        });
        app.run_monitor(|f| Ok(f()));
        assert_eq!(!app.fail_box.is_empty(), boxed, "{code}");
    }
}

struct Sudo(i32);

impl Launcher for Sudo {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("the terminal job uses run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudo owns the terminal")
    }
    fn wait_key(&self) {}
    fn run_shell(&self, _: &[OsString], _: &Path) -> Result<i32, String> {
        Ok(self.0)
    }
}

#[test]
fn below_the_single_panel_width_the_pane_takes_the_whole_screen() {
    let (_fake, _t, mut app) = env();
    screen(&mut app, 79, 20);
    assert!(app.tool_full());
    screen(&mut app, 80, 20);
    assert!(!app.tool_full());
}

// ---- quitting stops the list readers (HDIR-369)

use super::docker_pane::{Stall, UNHURRIED};

impl crate::services_run::Transport for Stall {
    fn run(
        &self,
        _: &[String],
        _: Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::session::CmdOutput {
        self.until_cancelled(cancel, Duration::from_millis(50))
    }
    fn stream(&self, _: &[String]) -> Result<crate::session::Stream, String> {
        Err(String::new())
    }
    fn tty_argv(&self, _: &[String]) -> Result<Vec<OsString>, String> {
        Ok(vec![])
    }
    fn host(&self) -> Option<String> {
        None
    }
    fn is_root(&self, _: &std::sync::atomic::AtomicBool) -> Option<bool> {
        None
    }
}

fn quit(app: &mut App) {
    app.terminate();
    app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
}

#[test]
fn quitting_waits_until_every_services_reader_has_ended() {
    // open at the quit; closed just before it; the scope switched, which
    // leaves the old scope's reader behind
    for case in ["open", "closed", "scope"] {
        let stall = Arc::new(Stall::default());
        let (_t, mut app, _f) = fixture_trash();
        app.reader_stop = UNHURRIED;
        app.services_local = Some(stall.clone());
        app.panel_action(Action::Services);
        wait_for(&mut app, "systemctl runs", |_| stall.started() == 1);
        let mut readers = 1;
        if case == "closed" {
            app.panel_action(Action::Services);
        } else if case == "scope" {
            app.services.as_mut().unwrap().toggle_scope();
            wait_for(&mut app, "the other scope", |_| stall.started() == 2);
            readers = 2;
        }
        quit(&mut app);
        assert_eq!(stall.ended(), readers, "{case}");
    }
}

#[test]
fn quitting_waits_until_the_ssh_of_a_servers_services_reader_is_stopped() {
    let stall = Arc::new(Stall::default());
    let (_t, mut app, _f) = fixture_trash();
    app.reader_stop = UNHURRIED;
    app.panels[0].location = Location::Remote(stall.server());
    app.panel_action(Action::Services);
    wait_for(&mut app, "ssh runs", |_| stall.started() == 1);
    quit(&mut app);
    assert_eq!(stall.ended(), 1);
}

#[test]
fn services_the_mouse_goes_to_a_row() {
    let (_fake, _t, mut app) = env();
    super::mouse::rows_take_the_cursor(&mut app, 2);
}

// ---- what does not work now is dim, and says why (HDIR-431)

#[test]
fn why_not_the_services_menu_table() {
    use crate::leader::Cmd::{self, Action as Act, Key};
    const UP: &str = "이미 실행 중임";
    const DOWN: &str = "실행 중이 아님";
    let cmds: [Cmd; 6] = [
        Key(2),
        Key(4),
        Key(5),
        Key(6),
        Act(Action::Enter),
        Act(Action::Quit),
    ];
    let check = |app: &App, state: &str, want: [Option<&str>; 6]| {
        for (cmd, want) in cmds.iter().zip(want) {
            let got = app.why_not_cmd(Context::Services, *cmd);
            assert_eq!(got.as_deref(), want, "{state}: {cmd:?}");
        }
    };
    // the failed one is first
    let (_f, _t, mut app) = env();
    check(&app, "stopped", [None, Some(DOWN), None, None, None, None]);
    press(&mut app, KeyCode::Down);
    check(&app, "running", [Some(UP), None, None, None, None, None]);
    let pane = app.services.as_mut().unwrap();
    assert!(pane.start_op(Op::Restart, Scope::User, "why.service"));
    let b = Some(crate::services_view::busy());
    check(&app, "busy", [Some(UP), b, b, None, None, None]);

    let (_t, app) = open_with(&FakeSystemd::listing(""));
    let e = Some("서비스가 없음");
    check(&app, "empty", [e, e, e, None, e, None]);

    let (_t, mut app, _f) = fixture_trash();
    app.services_local = Some(FakeSystemd::listing(&sample()));
    app.panel_action(Action::Services);
    let l = Some("읽는 중…");
    check(&app, "loading", [l, l, l, None, l, None]);
}

#[test]
fn why_not_a_dim_services_entry_only_says_why_and_a_bright_one_works() {
    use crate::leader::Cmd;
    let (_t, mut app) = open_with(&FakeSystemd::listing(""));
    for (key, cmd) in [
        ('u', Cmd::Key(2)),
        ('s', Cmd::Key(4)),
        ('R', Cmd::Key(5)),
        ('l', Cmd::Action(Action::Enter)),
    ] {
        let why = app.why_not_cmd(Context::Services, cmd);
        assert!(why.is_some(), "{key}");
        app.status = None;
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.status, why, "{key}");
        assert!(app.dialog.is_none() && app.services.is_some(), "{key}");
    }
    let (_f, _t, mut app) = env();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('u'));
    assert!(app.dialog.is_some(), "start asks");
}
