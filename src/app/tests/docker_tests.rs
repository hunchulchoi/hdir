//! The Docker pane in the app (HDIR-197): opening it, the list, the actions
//! with their questions, the logs inside the window and the shell on the
//! terminal. Docker itself is never run: a test build starts with a
//! transport that has none, and these tests put fakes in its place.

use super::*;
use crate::docker::{Op, SHELL_PICK};
use crate::docker_run::fake::Fake as FakeDocker;
use crate::follow_src::State as FollowState;
use crate::launcher::Launcher;
use crate::testutil::{FakeCmd, FakeStreamCmd, fail, ok, session};
use std::sync::Mutex;

pub(super) fn id(c: char) -> String {
    c.to_string().repeat(64)
}

fn line(c: char, name: &str, image: &str, state: &str, status: &str) -> String {
    format!(
        "{{\"ID\":\"{}\",\"Names\":\"{name}\",\"Image\":\"{image}\",\"State\":\"{state}\",\
\"Status\":\"{status}\",\"Ports\":\"\",\"CreatedAt\":\"2024-05-01 10:00:00 +0900 KST\"}}\n",
        id(c)
    )
}

/// web (running), db (exited).
fn sample() -> String {
    [
        line('a', "web", "nginx:latest", "running", "Up 2 hours"),
        line('b', "db", "postgres:16", "exited", "Exited (0) 3 days ago"),
    ]
    .concat()
}

pub(super) fn later(app: &mut App) {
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

pub(super) fn wait_for(app: &mut App, what: &str, ok: impl Fn(&mut App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub(super) fn screen(app: &mut App, w: u16, h: u16) -> String {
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

/// An app whose docker is `fake`, with the pane open and its list in.
pub(super) fn open_with(fake: &Arc<FakeDocker>) -> (TempDir, App) {
    let (t, mut app, _f) = fixture_trash();
    app.docker_local = Some(fake.clone());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    (t, app)
}

pub(super) fn env() -> (Arc<FakeDocker>, TempDir, App) {
    let fake = FakeDocker::listing(&sample());
    let (t, app) = open_with(&fake);
    (fake, t, app)
}

/// F-key `n` answered "yes" to the red question (Left to the first button).
fn confirm(app: &mut App) {
    later(app);
    press(app, KeyCode::Left);
    later(app);
    press(app, KeyCode::Enter);
}

// ---- opening

#[test]
fn a_test_build_has_no_docker_unless_a_test_brings_one() {
    let (_t, app, _f) = fixture_trash();
    assert!(app.docker_local.is_some(), "never the real CLI in a test");
}

#[test]
fn the_action_the_leader_menu_and_the_palette_open_the_pane_and_close_it() {
    let fake = FakeDocker::listing(&sample());
    let (_t, mut app, _f) = fixture_trash();
    app.docker_local = Some(fake.clone());
    // leader: \ x k
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('k'));
    assert!(app.docker.is_some(), "opened");
    assert!(app.monitor.is_none() && app.du.is_none() && app.follow.is_none());
    // the same action closes it
    app.panel_action(Action::Docker);
    assert!(app.docker.is_none());
    app.panel_action(Action::Docker);
    press(&mut app, KeyCode::Esc);
    assert!(app.docker.is_none() && app.running, "Esc closes it");
    // the palette lists it and by its name
    assert_eq!(
        crate::palette::offer(Action::Docker),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::Docker));
    assert_eq!(Action::from_name("docker"), Some(Action::Docker));
}

#[test]
fn it_shares_the_place_with_the_other_panes_both_ways() {
    let (_f, _t, mut app) = env();
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.docker.is_none());
    app.panel_action(Action::Docker);
    assert!(app.docker.is_some() && app.monitor.is_none());
    app.panel_action(Action::DiskUsage);
    assert!(app.du.is_some() && app.docker.is_none());
    app.panel_action(Action::Docker);
    assert!(app.docker.is_some() && app.du.is_none());
}

#[test]
fn the_list_appears_with_the_running_one_first() {
    let (_f, _t, mut app) = env();
    let s = screen(&mut app, 210, 20);
    assert!(s.contains("Docker"), "{s}");
    assert!(
        s.contains("web") && s.contains("nginx:latest") && s.contains("Up 2 hours"),
        "{s}"
    );
    assert!(s.contains("db") && s.contains("Exited (0)"), "{s}");
    assert!(s.contains(&id('a')[..12]), "{s}");
    let web = s.lines().position(|l| l.contains("web")).unwrap();
    let db = s.lines().position(|l| l.contains("postgres")).unwrap();
    assert!(web < db, "{s}");
    // too narrow for two halves: full screen
    let narrow = screen(&mut app, 50, 12);
    assert!(narrow.contains("web"), "{narrow}");
}

#[test]
fn without_docker_the_pane_says_so_and_nothing_crashes() {
    // a test build's own transport: no docker at all
    let (_t, mut app, _f) = fixture_trash();
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the answer", |a| {
        a.docker.as_ref().is_some_and(|p| p.error().is_some())
    });
    let s = screen(&mut app, 100, 12);
    assert!(s.to_lowercase().contains("docker"), "{s}");
    assert!(
        s.contains(crate::i18n::t("찾을 수 없음", "not found")),
        "{s}"
    );
    // the keys do nothing harmful with no rows
    for k in [KeyCode::Enter, KeyCode::F(4), KeyCode::F(6), KeyCode::F(8)] {
        press(&mut app, k);
    }
    assert!(app.dialog.is_none() && app.pending_monitor_is_none());
}

#[test]
fn the_config_command_is_what_the_local_docker_is_looked_up_by() {
    let (_t, mut app) = configured(
        "[docker]\ncommand = \"hdir-no-such-container-tool\"\n",
        Some("truecolor"),
    );
    // the real lookup (not a fake), for a program no machine has
    app.docker_local = None;
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the answer", |a| {
        a.docker.as_ref().is_some_and(|p| p.error().is_some())
    });
    let why = app.docker.as_ref().unwrap().error().unwrap().to_string();
    assert!(why.contains("hdir-no-such-container-tool"), "{why}");
}

// ---- start, stop, restart, remove

#[test]
fn stop_asks_first_and_a_bare_enter_runs_nothing() {
    let (fake, _t, mut app) = env();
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
                PendingAction::DockerOp { op: Op::Stop, .. }
            ))
        ),
        "the red two-button question with Cancel chosen: {:?}",
        app.dialog
    );
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(!app.docker.as_ref().unwrap().busy());
    assert!(fake.actions().is_empty(), "nothing ran");
}

#[test]
fn confirming_stop_sends_the_command_with_the_id_after_a_double_dash() {
    let (fake, _t, mut app) = env();
    let before = fake.ps_calls();
    press(&mut app, KeyCode::F(4));
    confirm(&mut app);
    assert!(app.dialog.is_none());
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![vec!["stop".to_string(), "--".into(), id('a')]]
    );
    assert!(
        app.status.as_deref().unwrap().contains("web"),
        "{:?}",
        app.status
    );
    // the list is asked again at once, not at the next 3 s
    wait_for(&mut app, "the list again", |_| fake.ps_calls() > before);
}

#[test]
fn a_failure_of_docker_shows_its_words() {
    let fake = FakeDocker::new(|a| {
        if a[0] == "ps" {
            ok(&sample())
        } else {
            fail(1, "Error response from daemon: cannot stop\n")
        }
    });
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::F(4));
    confirm(&mut app);
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    assert_eq!(
        app.status.as_deref(),
        Some("Error response from daemon: cannot stop")
    );
}

#[test]
fn start_and_restart_ask_and_send_their_commands() {
    let (fake, _t, mut app) = env();
    press(&mut app, KeyCode::Down); // db, exited
    press(&mut app, KeyCode::F(2));
    assert!(matches!(
        &app.dialog,
        Some((_, PendingAction::DockerOp { op: Op::Start, .. }))
    ));
    // start is not red: Enter takes the first button
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "start", |a| a.status.is_some());
    app.status = None;
    press(&mut app, KeyCode::F(5));
    confirm(&mut app);
    wait_for(&mut app, "restart", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![
            vec!["start".to_string(), "--".into(), id('b')],
            vec!["restart".to_string(), "--".into(), id('b')],
        ]
    );
}

#[test]
fn removing_a_running_container_names_it_and_asks_for_force() {
    let (fake, _t, mut app) = env();
    press(&mut app, KeyCode::F(8)); // web runs
    let Some((
        Dialog::Choice {
            message, options, ..
        },
        PendingAction::DockerOp { op, .. },
    )) = &app.dialog
    else {
        panic!("{:?}", app.dialog);
    };
    assert_eq!(*op, Op::RemoveForce);
    let text = message.join("\n");
    assert!(
        text.contains("web") && text.contains("nginx:latest"),
        "{text}"
    );
    assert!(text.contains("rm -f"), "{text}");
    assert!(
        options[0]
            .to_lowercase()
            .contains(crate::i18n::t("강제", "force")),
        "{options:?}"
    );
    // a bare Enter cancels
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(fake.actions().is_empty());
    // confirmed: rm -f
    press(&mut app, KeyCode::F(8));
    confirm(&mut app);
    wait_for(&mut app, "rm", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![vec!["rm".to_string(), "-f".into(), "--".into(), id('a')]]
    );
}

#[test]
fn removing_a_stopped_container_is_a_plain_rm() {
    let (fake, _t, mut app) = env();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    assert!(matches!(
        &app.dialog,
        Some((_, PendingAction::DockerOp { op: Op::Remove, name, .. })) if name == "db"
    ));
    confirm(&mut app);
    wait_for(&mut app, "rm", |a| a.status.is_some());
    assert_eq!(
        fake.actions(),
        vec![vec!["rm".to_string(), "--".into(), id('b')]]
    );
}

#[test]
fn a_hostile_name_is_made_safe_in_the_question_and_the_status() {
    let text = format!(
        "{{\"ID\":\"{}\",\"Names\":\"x\\u001b[2Jy\",\"Image\":\"i\",\"State\":\"exited\",\"Status\":\"Exited\"}}\n",
        id('c')
    );
    let fake = FakeDocker::listing(&text);
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::F(8));
    let Some((Dialog::Choice { message, .. }, _)) = &app.dialog else {
        panic!("{:?}", app.dialog);
    };
    assert!(message.iter().all(|l| !l.contains('\u{1b}')), "{message:?}");
    confirm(&mut app);
    wait_for(&mut app, "rm", |a| a.status.is_some());
    assert!(!app.status.as_deref().unwrap().contains('\u{1b}'));
}

// ---- logs

#[test]
fn enter_opens_the_logs_inside_the_window_and_they_follow() {
    let (fake, _t, mut app) = env();
    let child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    assert!(app.follow.is_none(), "not beside the panel");
    let f = app.tool_log().expect("the log in the window");
    assert!(f.path.to_string_lossy().contains("web"), "{:?}", f.path);
    assert!(app.docker.is_some(), "the pane waits behind it");
    wait_for(&mut app, "the stream", |_| {
        !fake.streams.argvs.lock().unwrap().is_empty()
    });
    assert_eq!(
        fake.streams.argvs.lock().unwrap()[0],
        vec!["logs", "-f", "--tail", "500", "--", id('a').as_str()]
    );
    child.stdout("첫 줄\nsecond line\n".as_bytes());
    wait_for(&mut app, "the text", |a| {
        a.tool_log()
            .is_some_and(|f| f.state == FollowState::Following)
            && screen_has(a, "second line")
    });
    // Esc closes the logs and the list is back
    press(&mut app, KeyCode::Esc);
    assert!(app.tool_log().is_none());
    let s = screen(&mut app, 200, 20);
    assert!(s.contains("nginx:latest"), "{s}");
    child.wait_killed();
}

fn screen_has(app: &mut App, text: &str) -> bool {
    screen(app, 120, 20).contains(text)
}

#[test]
fn another_pane_replaces_the_hidden_docker_pane() {
    let (fake, _t, mut app) = env();
    let _child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    assert!(app.tool_log().is_some() && app.follow.is_none());
    // (the logs keep every key: only the action gets another pane up)
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.docker.is_none() && app.follow.is_none());
    // the action while the logs show closes both
    let (fake, _t, mut app) = env();
    let _child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    app.panel_action(Action::Docker);
    assert!(app.docker.is_none() && app.follow.is_none());
}

// ---- the shell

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
        // the remote command as it was before the login-safe wrapper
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
fn f6_suspends_and_runs_docker_exec_with_bash_then_sh_on_the_terminal() {
    let (fake, _t, mut app) = env();
    let term = term();
    app.launcher = term.clone();
    assert!(!app.has_pending_monitor());
    app.burst = true;
    press(&mut app, KeyCode::F(6));
    app.burst = false;
    assert!(!app.has_pending_monitor(), "one key of a paste");
    press(&mut app, KeyCode::F(6));
    assert!(app.has_pending_monitor(), "queued for the main loop");
    assert!(
        term.log.lock().unwrap().is_empty(),
        "nothing runs before the suspend"
    );
    let log = run_terminal(&mut app, &term);
    assert_eq!(
        fake.ttys.lock().unwrap().clone(),
        vec![vec![
            "exec".to_string(),
            "-it".into(),
            "--".into(),
            id('a'),
            "sh".into(),
            "-c".into(),
            SHELL_PICK.into()
        ]]
    );
    assert_eq!(
        log,
        vec![
            "suspend".to_string(),
            format!(
                "shell fake-docker|exec|-it|--|{}|sh|-c|{SHELL_PICK} @{}",
                id('a'),
                // the home: focus may have moved to a server's panel
                std::env::home_dir()
                    .unwrap_or_else(|| PathBuf::from("/"))
                    .display()
            ),
            "resume".to_string()
        ]
    );
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("web")),
        "{:?}",
        app.status
    );
    assert!(app.docker.is_some(), "the pane is still there");
}

#[test]
fn a_shell_is_refused_for_a_stopped_container_and_a_failing_one_reports() {
    let (_f, _t, mut app) = env();
    let term = term();
    app.launcher = term.clone();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(6));
    assert!(!app.has_pending_monitor());
    assert!(app.status.is_some());
    press(&mut app, KeyCode::Up);
    *term.result.lock().unwrap() = Ok(126);
    press(&mut app, KeyCode::F(6));
    run_terminal(&mut app, &term);
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains("126")),
        "{:?}",
        app.status
    );
}

// ---- a server

fn server_cmd() -> Arc<FakeCmd> {
    let list = sample();
    FakeCmd::new(move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or("");
        if cmd.contains("'ps'") {
            ok(&list)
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
fn on_a_server_panel_the_list_and_the_actions_go_through_its_session() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Docker);
    assert_eq!(app.docker.as_ref().unwrap().host().as_deref(), Some("prod"));
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    let s = screen(&mut app, 120, 20);
    assert!(
        s.contains("web") && s.contains("@prod") || s.contains("prod"),
        "{s}"
    );
    let sent = cmd.remote_cmds();
    assert!(
        sent[0].contains("command -v docker || command -v podman"),
        "{sent:?}"
    );
    assert!(sent[0].contains("'ps' '-a' '--no-trunc'"), "{sent:?}");
    // stop
    press(&mut app, KeyCode::F(4));
    confirm(&mut app);
    wait_for(&mut app, "the answer", |a| a.status.is_some());
    let sent = cmd.remote_cmds();
    assert!(
        sent.iter()
            .any(|c| c.contains(&format!("'stop' '--' '{}'", id('a')))),
        "{sent:?}"
    );
    // nothing ran on this computer: the fake of this computer's docker is
    // the test build's, which has none
    assert!(app.docker_local.is_some());
}

#[test]
fn on_a_server_the_shell_is_ssh_t_and_the_logs_are_a_stream_over_the_session() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    let term = term();
    app.launcher = term.clone();
    press(&mut app, KeyCode::F(6));
    let log = run_terminal(&mut app, &term);
    let shell = &log[1];
    assert!(shell.starts_with("shell ssh|"), "{shell}");
    assert!(shell.contains("|-t|"), "{shell}");
    assert!(shell.contains("cd -- '/srv/my app'"), "{shell}");
    assert!(
        shell.contains(&format!("'exec' '-it' '--' '{}'", id('a'))),
        "{shell}"
    );
    assert!(shell.ends_with("@."), "no local folder: {shell}");
    // the logs: a long-lived child on the same session
    let streams = FakeStreamCmd::new();
    *streams.run_out.lock().unwrap() = sample().into_bytes();
    let child = streams.child();
    let (_t, mut app, _f) = fixture_trash();
    app.panels[0].location = Location::Remote(streams.session());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the stream", |_| {
        !streams.remote_cmds().is_empty()
    });
    let sent = streams.remote_cmds();
    assert!(
        sent[0].contains(&format!("'logs' '-f' '--tail' '500' '--' '{}'", id('a'))),
        "{sent:?}"
    );
    child.stdout(b"remote line\n");
    wait_for(&mut app, "the text", |a| screen_has(a, "remote line"));
    // closing the log ends the server's process
    press(&mut app, KeyCode::Esc);
    child.wait_killed();
}

#[test]
fn a_dead_server_session_does_not_open_the_pane() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    if let Location::Remote(s) = &app.panels[0].location {
        s.set_alive(false);
    }
    app.panel_action(Action::Docker);
    assert!(app.docker.is_none());
    assert!(app.status.is_some());
    assert!(cmd.remote_cmds().is_empty());
}

#[test]
fn the_host_in_a_question_is_made_safe_and_no_docker_can_be_asked_for_by_env() {
    use super::super::docker_glue::{host_suffix, no_docker_by_env};
    assert_eq!(host_suffix(None), "");
    assert_eq!(host_suffix(Some("prod".into())), " @prod");
    let s = host_suffix(Some("a\u{1b}[2Jb\nc".into()));
    assert!(!s.contains('\u{1b}') && !s.contains('\n'), "{s:?}");
    assert!(!no_docker_by_env(None));
    assert!(!no_docker_by_env(Some(std::ffi::OsStr::new(""))));
    assert!(no_docker_by_env(Some(std::ffi::OsStr::new("1"))));
}

#[test]
fn the_list_is_not_asked_while_the_logs_hide_the_pane_and_is_again_after() {
    let (fake, _t, mut app) = env();
    let child = fake.streams.child();
    press(&mut app, KeyCode::Enter);
    assert!(app.tool_log().is_some());
    // the pane saw the log on the next tick
    app.tick();
    std::thread::sleep(Duration::from_millis(100));
    app.tick();
    let n = fake.ps_calls();
    app.docker.as_mut().unwrap().refresh_for_test();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(fake.ps_calls(), n, "paused: not even a refresh asks");
    press(&mut app, KeyCode::Esc);
    app.tick();
    wait_for(&mut app, "asks again", |_| fake.ps_calls() > n);
    drop(child);
}

/// A window that opens by itself must not take what is typed into the
/// filter of a pane beside the panel (its Enter would answer it).
#[test]
fn a_finished_checksum_waits_while_the_filter_is_typed() {
    let (_fake, _t, mut app) = env();
    screen(&mut app, 160, 24);
    assert!(app.docker_takes_keys() && !app.tool_full());
    press(&mut app, KeyCode::Char('/'));
    assert!(app.docker.as_ref().unwrap().typing());
    app.pending_checksum.push_back((
        Dialog::choice("checksum", vec![], vec!["copy".into()]),
        PendingAction::Checksum {
            sha256: String::new(),
            md5: String::new(),
        },
        None,
    ));
    app.tick_checksum();
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::Char('w'));
    press(&mut app, KeyCode::Enter);
    assert!(!app.docker.as_ref().unwrap().typing());
    app.tick_checksum();
    assert!(app.dialog.is_some());
}

#[test]
fn a_failed_docker_action_opens_the_box() {
    let fake = FakeDocker::new(|a| {
        if a.first().map(String::as_str) == Some("ps") {
            crate::testutil::ok(&sample())
        } else {
            crate::testutil::fail(1, "boom: no such container")
        }
    });
    let (_t, mut app) = open_with(&fake);
    app.run_docker_op(crate::docker::Op::Stop, &id('a'), "web");
    wait_for(&mut app, "the answer", |a| !a.fail_box.is_empty());
    let b = app.fail_box.waiting().next().unwrap();
    assert!(b.details[0].contains("no such container"), "{b:?}");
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

/// A cap on the readers' wait that no loaded machine reaches: where a test
/// asserts that a reader has ended once quit returned, this proves the order.
pub(super) const UNHURRIED: Duration = Duration::from_secs(30);

/// A list command that runs until it is cancelled (`obeys`) or the test
/// releases it, and takes a moment to be gone after that.
#[derive(Default)]
pub(super) struct Stall {
    pub deaf: bool,
    pub release: std::sync::atomic::AtomicBool,
    pub started: std::sync::atomic::AtomicUsize,
    pub ended: std::sync::atomic::AtomicUsize,
}

impl Stall {
    pub fn deaf() -> Arc<Self> {
        Arc::new(Self {
            deaf: true,
            ..Self::default()
        })
    }

    pub fn until_cancelled(
        &self,
        cancel: &std::sync::atomic::AtomicBool,
        linger: Duration,
    ) -> crate::session::CmdOutput {
        use std::sync::atomic::Ordering::SeqCst;
        self.started.fetch_add(1, SeqCst);
        let start = Instant::now();
        while !(!self.deaf && cancel.load(SeqCst))
            && !self.release.load(SeqCst)
            && start.elapsed() < Duration::from_secs(60)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(linger);
        self.ended.fetch_add(1, SeqCst);
        ok("")
    }

    pub fn started(&self) -> usize {
        self.started.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn ended(&self) -> usize {
        self.ended.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A panel on a server whose every command is this one.
    pub fn server(self: &Arc<Self>) -> Arc<crate::session::RemoteSession> {
        server_of(Arc::clone(self) as Arc<dyn crate::session::Cmd>)
    }
}

/// A session on a server whose commands are run by `cmd`.
pub(super) fn server_of(cmd: Arc<dyn crate::session::Cmd>) -> Arc<crate::session::RemoteSession> {
    Arc::new(crate::session::RemoteSession::new(
        "prod".into(),
        crate::remote::SshTarget {
            host: "prod-web".into(),
            port: None,
            control_path: PathBuf::from("/tmp/hdir-1/cm-%C"),
        },
        crate::remote::RemoteOs::Linux,
        crate::remote::ScpMode::Sftp,
        cmd,
    ))
}

impl crate::session::Cmd for Stall {
    fn run(&self, _: &[OsString]) -> crate::session::CmdOutput {
        ok("")
    }
    fn run_interactive(&self, _: &[OsString]) -> crate::session::CmdOutput {
        ok("")
    }
    fn run_cancellable(
        &self,
        _: &[OsString],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> crate::session::CmdOutput {
        self.until_cancelled(cancel, Duration::from_millis(50))
    }
    /// Far over the linger: the order is proved, not raced.
    fn stop_grace(&self) -> Duration {
        Duration::from_secs(30)
    }
}

impl crate::docker_run::Transport for Stall {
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
    fn tty_argv(&self, _: &[String]) -> Result<Vec<OsString>, crate::docker::DockerError> {
        Ok(vec![])
    }
    fn host(&self) -> Option<String> {
        None
    }
    fn asked_program(&self) -> Option<String> {
        None
    }
}

fn quit_within(app: &mut App, limit: Duration) -> Duration {
    app.terminate();
    let start = Instant::now();
    app.quit_jobs(limit, &mut Vec::new());
    start.elapsed()
}

fn quit(app: &mut App) -> Duration {
    quit_within(app, Duration::from_secs(30))
}

#[test]
fn quitting_waits_until_the_docker_reader_has_ended() {
    // the window open at the quit, and one closed just before it
    for close_first in [false, true] {
        let stall = Arc::new(Stall::default());
        let (_t, mut app, _f) = fixture_trash();
        app.reader_stop = UNHURRIED;
        app.docker_local = Some(stall.clone());
        app.panel_action(Action::Docker);
        wait_for(&mut app, "ps runs", |_| stall.started() == 1);
        if close_first {
            app.panel_action(Action::Docker);
        }
        let took = quit(&mut app);
        assert_eq!(stall.ended(), 1, "closed first: {close_first}");
        assert!(took < UNHURRIED, "{took:?}");
    }
}

#[test]
fn closing_the_docker_window_stops_its_reader() {
    let stall = Arc::new(Stall::default());
    let (_t, mut app, _f) = fixture_trash();
    app.docker_local = Some(stall.clone());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "ps runs", |_| stall.started() == 1);
    app.panel_action(Action::Docker);
    wait_for(&mut app, "ps is stopped", |_| stall.ended() == 1);
}

#[test]
fn quitting_waits_only_so_long_for_a_reader_that_ignores_cancel() {
    let stall = Stall::deaf();
    let (_t, mut app, _f) = fixture_trash();
    app.docker_local = Some(stall.clone());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "ps runs", |_| stall.started() == 1);
    let took = quit(&mut app);
    let ended = stall.ended();
    stall
        .release
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(ended, 0);
    assert!(took >= Duration::from_millis(500), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn a_hurried_quit_does_not_wait_for_a_reader_over_its_limit() {
    let stall = Stall::deaf();
    let (_t, mut app, _f) = fixture_trash();
    // a quit that overran its limit would wait all of this
    app.reader_stop = UNHURRIED;
    app.docker_local = Some(stall.clone());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "ps runs", |_| stall.started() == 1);
    let took = quit_within(&mut app, Duration::ZERO);
    stall
        .release
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(took < UNHURRIED / 3, "{took:?}");
}

#[test]
fn quitting_waits_until_the_ssh_of_a_servers_docker_reader_is_stopped() {
    let stall = Arc::new(Stall::default());
    let (_t, mut app, _f) = fixture_trash();
    app.reader_stop = UNHURRIED;
    app.panels[0].location = Location::Remote(stall.server());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "ssh runs", |_| stall.started() == 1);
    quit(&mut app);
    assert_eq!(stall.ended(), 1);
}

#[test]
fn docker_the_mouse_goes_to_a_row_and_two_presses_show_its_log() {
    let (_fake, _t, mut app) = env();
    super::mouse::rows_take_the_cursor(&mut app, 2);
    let line = app.mouse.spots.lines()[0];
    super::mouse::double_click(&mut app, line);
    assert!(app.docker.as_ref().unwrap().log.is_some());
}

/// The rows beside a window over the list are not pressed: that window has
/// the arrows.
#[test]
fn docker_rows_are_not_pressed_beside_a_failure() {
    let (_fake, _t, mut app) = env();
    // the screens compared below show the time: no minute may pass
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    app.mono = super::job_window::fake_mono;
    draw_app(&mut app, 100, 24);
    let lines = app.mouse.spots.lines();
    let items = (0..80).map(|i| format!("item {i:02}")).collect();
    app.tell_failure(crate::fail_box::Failure::new("안 됨", "까닭", items));
    let shot = draw_app(&mut app, 100, 24);
    super::job_window::advance(1000);
    for line in lines.iter().rev() {
        assert!(!super::mouse::click_unseen(&mut app, (line.x, line.y)));
    }
    assert_eq!(draw_app(&mut app, 100, 24), shot);
}

#[test]
fn the_list_stays_as_it_was_left_and_a_double_press_on_a_stack_folds_it() {
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let line = format!(
        "{{\"ID\":\"{}\",\"Names\":\"shop-web-1\",\"State\":\"running\",\"Status\":\"Up\",\"Labels\":\"com.docker.compose.project=shop\"}}\n",
        "a".repeat(64)
    );
    let fake = FakeDocker::listing(&line);
    let (_t, mut app) = open_with(&fake);
    app.mono = super::job_window::fake_mono;
    draw_text(&mut app, 120, 40);
    super::job_window::advance(1000);
    let screen = draw_text(&mut app, 120, 40);
    let row = screen.lines().position(|l| l.contains("[-] shop")).unwrap();
    let press_at = |app: &mut App| {
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 80,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        });
    };
    press_at(&mut app);
    draw_text(&mut app, 120, 40);
    press_at(&mut app);
    let screen = draw_text(&mut app, 120, 40);
    assert!(screen.contains("[+] shop"), "{screen}");
    assert!(app.dialog.is_none() && app.tool_log().is_none());
    // one list: kept for the next time the window opens
    press(&mut app, KeyCode::Char('s'));
    app.panel_action(Action::Docker);
    assert!(app.docker.is_none());
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    let screen = draw_text(&mut app, 120, 40);
    assert!(
        screen.contains("shop-web-1") && !screen.contains("] shop"),
        "{screen}"
    );
}

// ---- what does not work now is dim, and says why (HDIR-431)

#[test]
fn why_not_the_docker_menu_table() {
    use crate::leader::Cmd::{self, Action as Act, Key, Letter};
    const UP: &str = "이미 실행 중임";
    const DOWN: &str = "실행 중이 아님";
    const SHELL: &str = "실행 중인 컨테이너에서만 셸을 열 수 있음";
    const LOADING: &str = "읽는 중…";
    const NONE: &str = "컨테이너가 없음";
    let busy = crate::docker_view::busy();
    let cmds: [Cmd; 8] = [
        Key(2),
        Key(4),
        Key(5),
        Key(6),
        Key(8),
        Letter('o'),
        Act(Action::Enter),
        Act(Action::Quit),
    ];
    let check = |app: &App, state: &str, want: [Option<&str>; 8]| {
        for (cmd, want) in cmds.iter().zip(want) {
            let got = app.why_not_cmd(Context::Docker, *cmd);
            assert_eq!(got.as_deref(), want, "{state}: {cmd:?}");
        }
    };
    let (_f, _t, mut app) = env();
    check(
        &app,
        "running",
        [Some(UP), None, None, None, None, None, None, None],
    );
    press(&mut app, KeyCode::Down);
    check(
        &app,
        "stopped",
        [None, Some(DOWN), None, Some(SHELL), None, None, None, None],
    );
    // an action on its way (no tick: its answer is not taken)
    press(&mut app, KeyCode::Up);
    let pane = app.docker.as_mut().unwrap();
    assert!(pane.start_op(Op::Restart, &id('q'), "other"));
    let b = Some(busy);
    check(&app, "busy", [Some(UP), b, b, None, b, None, None, None]);

    let fake = FakeDocker::listing("");
    let (_t, app) = open_with(&fake);
    let e = Some(NONE);
    check(&app, "empty", [e, e, e, e, e, e, e, None]);

    let (_t, mut app, _f) = fixture_trash();
    app.docker_local = Some(FakeDocker::listing(&sample()));
    app.panel_action(Action::Docker);
    let l = Some(LOADING);
    check(&app, "loading", [l, l, l, l, l, l, l, None]);
}

#[test]
fn why_not_a_dim_docker_entry_only_says_why_and_a_bright_one_works() {
    use crate::leader::Cmd;
    let fake = FakeDocker::listing("");
    let (_t, mut app) = open_with(&fake);
    // (they did nothing at all, silently)
    for (key, cmd) in [
        ('u', Cmd::Key(2)),
        ('s', Cmd::Key(4)),
        ('R', Cmd::Key(5)),
        ('e', Cmd::Key(6)),
        ('d', Cmd::Key(8)),
        ('o', Cmd::Letter('o')),
        ('l', Cmd::Action(Action::Enter)),
    ] {
        let why = app.why_not_cmd(Context::Docker, cmd);
        assert!(why.is_some(), "{key}");
        app.status = None;
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.status, why, "{key}");
        assert!(app.dialog.is_none() && app.docker.is_some(), "{key}");
    }
    let (_f, _t, mut app) = env();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('s'));
    assert!(app.dialog.is_some(), "stop asks");
}

#[test]
fn why_not_dim_entries_are_drawn_dim_in_the_menu_and_on_the_help_page() {
    let (_f, _t, mut app) = env();
    let faded = app.theme.faded(app.theme.dialog_fg, app.theme.dialog_bg);
    press(&mut app, KeyCode::Char('\\'));
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    // the label after its letter, wherever the popup put the entry
    let dim = |key: &str, label: &str| {
        for y in 0..30 {
            let row: Vec<&str> = (0..100).map(|x| buf[(x, y)].symbol()).collect();
            for x in 0..100 {
                let text: String = row[x..].concat().replace(' ', "");
                if row[x] == key && text.starts_with(&format!("{key}{label}")) {
                    let first = label.chars().next().unwrap().to_string();
                    let at = (x + 1..100).find(|&i| row[i] == first).unwrap();
                    return buf[(at as u16, y)].fg == faded;
                }
            }
        }
        panic!("{key} {label} is not drawn");
    };
    assert!(dim("u", "시작"), "start on a running container");
    assert!(!dim("s", "중지"), "stop on it works");
    press(&mut app, KeyCode::Esc);

    let sections = app.page_tables_for_tests();
    let led = |r: &crate::help_table::Row| matches!(r, crate::help_table::Row::Pair { key, .. } if key.starts_with('\\'));
    let docker = sections
        .iter()
        .find(|s| s.title == "Docker" && s.rows.iter().any(led))
        .unwrap();
    let off = |key: &str| {
        docker.rows.iter().any(
            |r| matches!(r, crate::help_table::Row::Pair { key: k, off: true, .. } if k == key),
        )
    };
    assert!(off("\\ u"), "{:?}", docker.rows);
    assert!(!off("\\ s"));
}

#[test]
fn why_not_the_docker_menu_on_a_stack_line() {
    use crate::leader::Cmd::{self, Action as Act, Key, Letter};
    const ONE: &str = "컨테이너 하나에 하는 일: 컨테이너 줄에서 누름";
    let labelled = sample().replace(
        "\"State\"",
        "\"Labels\":\"com.docker.compose.project=shop\",\"State\"",
    );
    let fake = FakeDocker::listing(&labelled);
    let (_t, mut app) = open_with(&fake);
    press(&mut app, KeyCode::Up);
    let cmds: [Cmd; 8] = [
        Key(2),
        Key(4),
        Key(5),
        Key(6),
        Key(8),
        Letter('o'),
        Act(Action::Enter),
        Act(Action::Quit),
    ];
    let o = Some(ONE);
    for (cmd, want) in cmds.iter().zip([o, o, o, o, o, None, None, None]) {
        let got = app.why_not_cmd(Context::Docker, *cmd);
        assert_eq!(got.as_deref(), want, "{cmd:?}");
    }
}

// ---- the details (HDIR-515)

const INSPECT: &str = r#"[{"Id":"aaaa","Name":"/web","Config":{"Image":"nginx","Env":["API_KEY=1"]},"State":{"Status":"running","Pid":7,"Running":true}}]"#;

fn details_env(out: crate::session::CmdOutput) -> (Arc<FakeDocker>, TempDir, App) {
    let list = sample();
    let fake = FakeDocker::new(move |a| if a[0] == "ps" { ok(&list) } else { out.clone() });
    let (t, app) = open_with(&fake);
    (fake, t, app)
}

fn details_read(app: &App) -> bool {
    app.docker
        .as_ref()
        .and_then(|p| p.inspect.as_ref())
        .is_some_and(|i| i.view.is_some())
}

#[test]
fn f3_and_i_open_the_details_and_esc_goes_back() {
    for open in [KeyCode::F(3), KeyCode::Char('i')] {
        let (_f, _t, mut app) = details_env(ok(INSPECT));
        press(&mut app, open);
        wait_for(&mut app, "the details", |a| details_read(a));
        let s = screen(&mut app, 120, 30);
        assert!(
            s.contains("Full details:") && s.contains("Name: web"),
            "{s}"
        );
        // no menu of the list's actions over the details
        press(&mut app, KeyCode::Char('\\'));
        assert!(app.leader.is_none());
        press(&mut app, KeyCode::Right);
        assert!(app.docker_takes_keys(), "Right unfolds, the keys stay");
        press(&mut app, KeyCode::Esc);
        assert!(app.docker.as_ref().is_some_and(|p| p.inspect.is_none()));
    }
}

fn details_line(app: &App) -> String {
    let pane = app.docker.as_ref().and_then(|p| p.inspect.as_ref());
    let view = pane.and_then(|i| i.view.as_ref()).expect("details");
    view.lines()[view.cursor()].trim().to_string()
}

fn down_to_state(app: &mut App) {
    for _ in 0..40 {
        if details_line(app).contains("State:") {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("no State line");
}

#[test]
fn left_folds_in_the_details_beside_the_files_and_does_not_leave_them() {
    let (_f, _t, mut app) = details_env(ok(INSPECT));
    app.active = 0;
    screen(&mut app, 120, 30);
    press(&mut app, KeyCode::Char('i'));
    wait_for(&mut app, "the details", |a| details_read(a));
    down_to_state(&mut app);
    press(&mut app, KeyCode::Right);
    assert_eq!(details_line(&app), "[-] State:");
    press(&mut app, KeyCode::Left);
    assert_eq!(details_line(&app), "[+] State: {3}");
    assert!(app.docker_takes_keys(), "Left folds, the keys stay");
}

#[test]
fn the_wheel_turns_the_details_while_the_files_have_the_keys() {
    let (_f, _t, mut app) = details_env(ok(INSPECT));
    app.active = 0;
    screen(&mut app, 120, 30);
    press(&mut app, KeyCode::Char('i'));
    wait_for(&mut app, "the details", |a| details_read(a));
    press(&mut app, KeyCode::Tab);
    assert!(!app.docker_takes_keys(), "the files have them");
    screen(&mut app, 120, 30);
    let before = details_line(&app);
    super::mouse::wheel(&mut app, 90, 8, true);
    assert_ne!(details_line(&app), before);
}

#[test]
fn y_in_the_details_puts_the_json_on_the_clipboard() {
    let (_f, _t, mut app) = details_env(ok(INSPECT));
    app.settings.clipboard = crate::clipboard::Mode::Osc52;
    press(&mut app, KeyCode::Char('i'));
    wait_for(&mut app, "the details", |a| details_read(a));
    press(&mut app, KeyCode::Char('y'));
    assert!(app.take_osc52().is_some(), "{:?}", app.status);
    let status = app.status.clone().unwrap_or_default();
    assert!(status.contains("가린"), "{status}");
}

#[test]
fn details_that_cannot_be_had_are_said_on_the_status_line() {
    let (_f, _t, mut app) = details_env(fail(1, "Error: No such container"));
    press(&mut app, KeyCode::F(3));
    wait_for(&mut app, "the reason", |a| {
        a.status
            .as_deref()
            .is_some_and(|s| s.contains("No such container"))
    });
    assert!(app.docker.as_ref().is_some_and(|p| p.inspect.is_none()));
}

#[test]
fn on_a_server_the_details_are_asked_over_its_session_quoted() {
    let cmd = server_cmd();
    let (_t, mut app) = remote_app(&cmd);
    app.panel_action(Action::Docker);
    wait_for(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    press(&mut app, KeyCode::F(3));
    wait_for(&mut app, "asked", |_| {
        cmd.remote_cmds().iter().any(|c| c.contains("inspect"))
    });
    let sent = cmd.remote_cmds();
    let want = format!("'inspect' '--type' 'container' '--' '{}'", id('a'));
    assert!(sent.iter().any(|c| c.contains(&want)), "{sent:?}");
}
