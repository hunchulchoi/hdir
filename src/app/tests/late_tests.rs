//! Late answers of the ways to go somewhere (HDIR-284): Ctrl+G, `cd` on a
//! server, a hotlist pair, a local folder chosen on a server panel, and an
//! ssh connection that succeeds late.

#[cfg(unix)]
use super::ssh_panels::{FakeSsh, connect_prod, env as ssh_env, script, submit, wait_remote};
use super::*;
use crate::goto::Landing;
use crate::places::HotEntry;
use std::sync::Mutex;
use std::sync::mpsc::channel;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;

/// Holds a worker until [`Gate::open`] (or a failsafe time, so that a test of
/// something that waits for it fails instead of hanging).
#[derive(Clone)]
struct Gate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Gate {
    fn new() -> Self {
        Gate(Arc::default())
    }
    fn wait(&self) {
        let open = self.0.0.lock().unwrap();
        drop(
            self.0
                .1
                .wait_timeout_while(open, Duration::from_secs(10), |o| !*o),
        );
    }
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

/// Tick until nothing is looked up, connected or loaded.
fn settle_all(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if app.task.is_none()
            && app.pair_wanted.is_none()
            && app.place_wanted.is_none()
            && (!app.is_connecting() || app.has_pending_master())
            && app.panels.iter().all(|p| p.loading.is_none())
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Run `start` without waiting for its answer.
fn unwaited(app: &mut App, start: impl FnOnce(&mut App)) {
    let wait = std::mem::replace(&mut app.cd_wait, Duration::ZERO);
    start(app);
    app.cd_wait = wait;
}

type Job = Box<dyn FnOnce() + Send>;

thread_local! {
    static HELD: std::cell::RefCell<Vec<Job>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The look-ups begun from now on (the real ones) do not run until
/// [`run_held`], and are not waited for.
pub(super) fn hold_lookups(app: &mut App) {
    app.cd_wait = Duration::ZERO;
    app.cd_spawn = |job| {
        HELD.with(|held| held.borrow_mut().push(job));
        Ok(())
    };
}

/// Run what [`hold_lookups`] kept back.
pub(super) fn run_held() {
    for job in HELD.take() {
        job();
    }
}

type Act = fn(&mut App);

/// The things a user does meanwhile. The cursor starts on `..`.
fn inputs() -> [(&'static str, Act); 6] {
    [
        ("Down", |a| press(a, KeyCode::Down)),
        ("Tab", |a| press(a, KeyCode::Tab)),
        ("command line", |a| press(a, KeyCode::Char(':'))),
        ("a mark", |a| {
            press(a, KeyCode::Down);
            press(a, KeyCode::Char(' '));
        }),
        ("F8", |a| {
            press(a, KeyCode::Down);
            press(a, KeyCode::F(8));
        }),
        ("dialog", |a| press(a, KeyCode::F(7))),
    ]
}

fn cancelled(app: &App) -> bool {
    app.status.as_deref() == Some("이동 취소")
}

fn waiting_note(app: &App) -> bool {
    app.status
        .as_deref()
        .unwrap_or_default()
        .contains("아무 키나")
}

/// The fixture, with a `Ctrl+G` to `adir` that hangs.
fn hung_goto() -> (TempDir, App, PathBuf, Gate) {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let gate = Gate::new();
    let (g, dir) = (gate.clone(), root.join("adir"));
    unwaited(&mut app, |a| {
        a.spawn_local_goto(move || {
            g.wait();
            Ok(Landing::Dir(dir))
        })
    });
    (t, app, root, gate)
}

#[test]
fn any_key_cancels_a_waiting_ctrl_g() {
    for (what, act) in inputs() {
        let (_t, mut app, root, gate) = hung_goto();
        assert!(waiting_note(&app), "{:?}", app.status);
        act(&mut app);
        assert!(app.task.is_none(), "{what}: the slot is free at once");
        if what == "Down" {
            assert!(
                cancelled(&app) && app.panels[0].cursor == 1,
                "{:?}",
                app.status
            );
        }
        gate.open();
        settle_all(&mut app);
        assert_eq!(app.panels[0].cwd, root, "{what}");
    }
}

#[test]
fn a_quick_ctrl_g_is_chosen_at_once() {
    let (_t, mut app) = fixture();
    press_mods(&mut app, KeyCode::Char('g'), CTRL);
    type_str(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_none());
    let asked = app.panels[0].loading.as_ref().map(|r| r.dir.clone());
    assert!(asked.expect("no tick was needed").ends_with("adir"));
}

#[test]
fn hung_ctrl_g_threads_stay_bounded() {
    let (_t, mut app) = fixture();
    let gate = Gate::new();
    for i in 0..5 {
        let g = gate.clone();
        press(&mut app, KeyCode::Down);
        unwaited(&mut app, |a| {
            a.spawn_local_goto(move || {
                g.wait();
                Err("late".into())
            })
        });
        assert_eq!(app.task.is_some(), i < 4, "{i}");
    }
    assert!(app.status.clone().unwrap().contains("응답하지 않음"));
    assert_eq!(app.cd_running(), 4);
    gate.open();
}

/// The right panel on the server, with a `cd sub` whose answer hangs.
#[cfg(unix)]
fn hung_remote_cd() -> (TempDir, App, Gate) {
    let (t, mut app, fake) = ssh_env();
    connect_prod(&mut app);
    let gate = Gate::new();
    let g = gate.clone();
    script(&fake, move |a| {
        let cmd = crate::testutil::remote_cmd(a).unwrap_or_default();
        if !cmd.contains("$PWD") {
            return None;
        }
        g.wait();
        Some(crate::session::CmdOutput {
            code: Some(0),
            stdout: b"/srv/data/sub\0".to_vec(),
            stderr: Vec::new(),
        })
    });
    unwaited(&mut app, |a| submit(a, "cd sub"));
    (t, app, gate)
}

#[cfg(unix)]
#[test]
fn any_key_cancels_a_waiting_cd_on_a_server() {
    for (what, act) in inputs() {
        let (_t, mut app, gate) = hung_remote_cd();
        assert!(waiting_note(&app), "{what}: {:?}", app.status);
        let cwd = app.panels[1].cwd.clone();
        act(&mut app);
        assert!(app.task.is_none(), "{what}");
        gate.open();
        settle_all(&mut app);
        assert_eq!(app.panels[1].cwd, cwd, "{what}");
    }
}

/// The fixture, with a hotlist pair (`adir`, `bdir`) whose check hangs.
fn hung_pair() -> (TempDir, App, PathBuf, Gate) {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let gate = Gate::new();
    let g = gate.clone();
    app.place_check = Arc::new(move |_| {
        g.wait();
        true
    });
    let pair = HotEntry::pair(root.join("adir"), root.join("bdir"), None);
    app.go_to_entry(pair);
    (t, app, root, gate)
}

#[test]
fn any_key_cancels_a_pair_being_checked() {
    for (what, act) in inputs() {
        let (_t, mut app, root, gate) = hung_pair();
        assert!(waiting_note(&app), "{what}: {:?}", app.status);
        act(&mut app);
        assert!(app.pair_wanted.is_none(), "{what}");
        if what == "Down" {
            assert!(cancelled(&app), "{:?}", app.status);
        }
        gate.open();
        settle_all(&mut app);
        assert_eq!(app.panels[0].cwd, root, "{what}");
        assert_eq!(app.panels[1].cwd, root, "{what}");
    }
}

#[cfg(unix)]
#[test]
fn any_key_cancels_a_local_folder_chosen_on_a_server_panel() {
    for (what, act) in inputs() {
        let (t, mut app, _f) = ssh_env();
        connect_prod(&mut app);
        let gate = Gate::new();
        let g = gate.clone();
        app.place_check = Arc::new(move |_| {
            g.wait();
            true
        });
        app.go_to_place(t.path().join("adir"));
        assert!(waiting_note(&app), "{what}: {:?}", app.status);
        act(&mut app);
        assert!(app.place_wanted.is_none(), "{what}");
        gate.open();
        settle_all(&mut app);
        assert!(app.panels[1].location.is_remote(), "{what}");
    }
}

#[test]
fn a_pair_checked_before_the_key_is_applied_first() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let (answered, done) = channel();
    let answered = Mutex::new(answered);
    app.place_check = Arc::new(move |_| {
        let _ = answered.lock().unwrap().send(());
        true
    });
    app.go_to_entry(HotEntry::pair(root.join("adir"), root.join("bdir"), None));
    for _ in 0..2 {
        done.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    // (the answer follows the second check at once)
    app.pair_await_answer();
    press(&mut app, KeyCode::Down);
    assert!(!cancelled(&app), "{:?}", app.status);
    let asked = |i: usize| app.panels[i].loading.as_ref().map(|r| r.dir.clone());
    assert!(asked(0).is_some_and(|d| d.ends_with("adir")));
    assert!(asked(1).is_some_and(|d| d.ends_with("bdir")));
}

// ---- an ssh connection that succeeds late ----

/// `:ssh prod` on the left panel, the server not answering yet.
#[cfg(unix)]
fn hung_ssh() -> (TempDir, App, Arc<FakeSsh>, Gate) {
    let (t, mut app, fake) = ssh_env();
    let gate = Gate::new();
    let g = gate.clone();
    script(&fake, move |a| {
        if crate::testutil::remote_cmd(a) == Some("uname -s") {
            g.wait();
        }
        None
    });
    submit(&mut app, "ssh prod");
    assert!(app.is_connecting());
    (t, app, fake, gate)
}

#[cfg(unix)]
fn remote(app: &App) -> bool {
    app.panels[0].location.is_remote()
}

#[cfg(unix)]
fn ready_note(app: &App) -> bool {
    let note = app.status.as_deref().unwrap_or_default();
    note.contains("연결 준비됨") && note.contains(":ssh prod")
}

#[cfg(unix)]
#[test]
fn a_connection_left_alone_opens_the_panel() {
    let (_t, mut app, _f, gate) = hung_ssh();
    gate.open();
    wait_remote(&mut app);
    assert!(remote(&app) && app.active == 0, "{:?}", app.status);
}

#[cfg(unix)]
#[test]
fn keys_do_not_cancel_a_connection_and_it_opens_nothing_over_a_window() {
    let windows: [(&str, Act); 4] = [
        ("command line", |a| press(a, KeyCode::Char(':'))),
        ("dialog", |a| press(a, KeyCode::F(7))),
        ("F8", |a| {
            press(a, KeyCode::Down);
            press(a, KeyCode::F(8));
        }),
        ("viewer", |a| {
            cursor_to(a, "f.txt");
            press(a, KeyCode::F(3));
        }),
    ];
    for (what, act) in windows {
        let (_t, mut app, _f, gate) = hung_ssh();
        act(&mut app);
        assert!(app.is_connecting(), "{what}: still connecting");
        gate.open();
        settle_all(&mut app);
        assert!(!remote(&app), "{what}");
        assert!(ready_note(&app), "{what}: {:?}", app.status);
    }
}

#[cfg(unix)]
#[test]
fn a_connection_does_not_take_a_panel_that_was_marked_or_has_gone_elsewhere() {
    let cases: [(&str, Act); 4] = [
        ("a mark", |a| {
            press(a, KeyCode::Down);
            press(a, KeyCode::Char(' '));
        }),
        ("Enter a folder", |a| {
            cursor_to(a, "adir");
            press(a, KeyCode::Enter);
        }),
        ("cd", |a| submit(a, "cd adir")),
        ("cd ~", |a| submit(a, "cd ~")),
    ];
    for (what, act) in cases {
        let (t, mut app, _f, gate) = hung_ssh();
        app.home_dir = Some(t.path().join("bdir"));
        act(&mut app);
        gate.open();
        settle_all(&mut app);
        assert!(!remote(&app), "{what}");
        assert!(ready_note(&app), "{what}: {:?}", app.status);
    }
}

#[cfg(unix)]
#[test]
fn the_ready_connection_opens_when_asked_for_again() {
    let (_t, mut app, fake, gate) = hung_ssh();
    submit(&mut app, "cd adir");
    gate.open();
    settle_all(&mut app);
    script(&fake, |_| None);
    submit(&mut app, "ssh prod");
    wait_remote(&mut app);
    assert!(
        remote(&app) && !app.has_pending_master(),
        "{:?}",
        app.status
    );
}

#[cfg(unix)]
#[test]
fn a_connection_after_tab_opens_its_panel_without_taking_the_keyboard() {
    let (_t, mut app, _f, gate) = hung_ssh();
    press(&mut app, KeyCode::Tab);
    gate.open();
    wait_remote(&mut app);
    assert!(remote(&app), "{:?}", app.status);
    assert_eq!(app.active, 1);
}

#[cfg(unix)]
#[test]
fn a_cd_newer_than_the_ssh_is_kept_when_the_connection_arrives() {
    let (_t, mut app, _f, gate) = hung_ssh();
    let root = app.panels[0].cwd.clone();
    let hold = Gate::new();
    let h = hold.clone();
    app.cd_lookup = Arc::new(move |cwd, p| {
        h.wait();
        crate::cmdline::reach(cwd, p)
    });
    unwaited(&mut app, |a| submit(a, "cd adir"));
    gate.open();
    wait_remote(&mut app);
    assert!(!remote(&app), "{:?}", app.status);
    assert!(app.cd_waiting(), "the newer wish is still waited for");
    hold.open();
    let start = Instant::now();
    while app.cd_waiting() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(5), "no answer");
    }
    settle_all(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("adir"));
}

#[test]
fn a_ctrl_g_thread_that_cannot_start_is_said() {
    let (_t, mut app) = fixture();
    app.cd_spawn = |_| Err(std::io::Error::other("no threads"));
    press_mods(&mut app, KeyCode::Char('g'), CTRL);
    type_str(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    assert!(
        app.status
            .clone()
            .unwrap_or_default()
            .contains("no threads")
    );
    assert!(app.task.is_none() && app.cd_running() == 0);
}
