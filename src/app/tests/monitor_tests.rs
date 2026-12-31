//! Alt+M: the system monitor pane in the app (its ports tab is the old
//! ports pane, the processes tab ends and finds processes the same way).

use super::*;
use crate::follow_src::Follower;
use crate::monitor::{ProcSnap, Snapshot as Sample, Worker};
use crate::monitor_view::{MonitorPane, Tab};
use crate::ports::{PortRow, Proto, RunError, Runner, Snapshot};
use crate::ports_view::PortsPane;
use std::sync::Mutex;

const ALT: KeyModifiers = KeyModifiers::ALT;

#[derive(Default)]
struct Spy {
    asked: Mutex<Vec<Vec<String>>>,
    /// What a program (`argv[0]`) prints; nothing by default.
    answers: Mutex<std::collections::HashMap<String, Result<String, RunError>>>,
}

impl Spy {
    fn answer(&self, program: &str, r: Result<String, RunError>) {
        self.answers.lock().unwrap().insert(program.into(), r);
    }

    fn ran(&self, program: &str) -> bool {
        self.asked.lock().unwrap().iter().any(|a| a[0] == program)
    }
}

impl Runner for Spy {
    fn run(&self, argv: &[String]) -> Result<String, RunError> {
        self.asked.lock().unwrap().push(argv.to_vec());
        self.answers
            .lock()
            .unwrap()
            .get(&argv[0])
            .cloned()
            .unwrap_or(Ok(String::new()))
    }
}

fn row(port: u16, pid: Option<u32>, name: &str) -> PortRow {
    PortRow {
        proto: Proto::Tcp,
        addr: "127.0.0.1".into(),
        port,
        pid,
        name: name.into(),
        exe: None,
        peer: None,
    }
}

fn snap() -> Snapshot {
    Snapshot {
        rows: vec![
            row(22, Some(100), "sshd"),
            row(8080, Some(4242), "Node 서버"),
            row(9000, None, ""),
        ],
        notes: vec![],
    }
}

fn pane(snap: Snapshot, spy: &Arc<Spy>, platform: crate::ports::Platform) -> MonitorPane {
    MonitorPane::with_parts(
        Worker::detached(crate::monitor::channel().1),
        ports_pane(snap, spy, platform),
        Tab::Ports,
    )
}

/// A monitor that measures nothing.
pub(super) fn idle() -> MonitorPane {
    let platform = crate::ports::Platform::Linux;
    pane(snap(), &Arc::new(Spy::default()), platform)
}

fn ports_pane(snap: Snapshot, spy: &Arc<Spy>, platform: crate::ports::Platform) -> PortsPane {
    PortsPane::with_source(
        Box::new(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(snap.clone()).unwrap();
            rx
        }),
        Arc::clone(spy) as Arc<dyn Runner>,
        platform,
    )
}

/// The processes tab over `procs`, as the app has it: the keys are the pane's.
fn procs_env(procs: Vec<ProcSnap>) -> (TempDir, App, Arc<Spy>, crate::coalesce::Sender<Sample>) {
    let (t, mut app, _f) = fixture_trash();
    let spy = Arc::new(Spy::default());
    let (tx, rx) = crate::monitor::channel();
    let p = MonitorPane::with_parts(
        Worker::detached(rx),
        ports_pane(snap(), &spy, crate::ports::Platform::Mac),
        Tab::Processes,
    );
    app.monitor = Some(p);
    tx.send(Sample {
        measured: true,
        procs,
        ..Sample::default()
    })
    .unwrap();
    app.tick();
    (t, app, spy, tx)
}

fn proc(pid: u32, name: &str) -> ProcSnap {
    ProcSnap::new(
        pid,
        "hun".into(),
        1.0 + pid as f32 / 1000.0,
        1000,
        name.into(),
        String::new(),
    )
}

fn env_with(snap: Snapshot) -> (TempDir, App, Arc<Spy>) {
    let (t, mut app, _f) = fixture_trash();
    let spy = Arc::new(Spy::default());
    app.monitor = Some(pane(snap, &spy, crate::ports::Platform::Linux));
    app.tick();
    (t, app, spy)
}

fn cols(app: &mut App, w: u16, h: u16, from: u16, to: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = from;
            while x < to {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn wait_status(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn alt_m_opens_and_closes_the_pane_and_it_has_the_keys() {
    let (_t, mut app, _f) = fixture_trash();
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.monitor.is_some(), "opened");
    assert!(app.du.is_none() && app.follow.is_none());
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.monitor.is_none(), "the key again closes it");
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_none() && app.running, "Esc closes it");
}

#[test]
fn it_excludes_the_disk_usage_and_follow_panes_both_ways() {
    let (_t, mut app, _f) = fixture_trash();
    press_mods(&mut app, KeyCode::Char('b'), ALT);
    assert!(app.du.is_some());
    // the window takes all keys: the other one comes from the palette or a
    // leader menu
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.du.is_none());
    app.panel_action(Action::DiskUsage);
    assert!(app.du.is_some() && app.monitor.is_none());
    // a follow pane goes when the ports open
    let (tx, rx) = std::sync::mpsc::channel();
    drop(tx);
    press(&mut app, KeyCode::Esc);
    app.follow = Some(FollowPane::with_follower(
        app.panels[0].cwd.join("f.txt"),
        Follower::detached(rx),
    ));
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.monitor.is_some() && app.follow.is_none());
}

#[test]
fn the_rows_show_in_a_window_over_the_panels() {
    let (_t, mut app, _spy) = env_with(snap());
    let all = cols(&mut app, 100, 20, 0, 100);
    assert!(!app.tool_full(), "a modal");
    assert!(all.contains(&format!("[{}]", Tab::Ports.label())), "{all}");
    assert!(
        all.contains("sshd") && all.contains("8080") && all.contains("Node"),
        "{all}"
    );
    assert!(all.contains("tcp"), "{all}");
}

#[test]
fn full_screen_comes_with_f_and_a_narrow_window() {
    let (_t, mut app, _spy) = env_with(snap());
    cols(&mut app, 100, 20, 0, 100);
    press(&mut app, KeyCode::Char('f'));
    assert!(app.tool_full());
    let all = cols(&mut app, 100, 20, 0, 100);
    assert!(all.contains("sshd") && !all.contains("SubDir"), "{all}");
    press(&mut app, KeyCode::Char('f'));
    assert!(!app.tool_full());
    // too narrow for a smaller one
    let narrow = cols(&mut app, 50, 20, 0, 50);
    assert!(narrow.contains("sshd") && app.tool_full(), "{narrow}");
}

#[test]
fn f8_asks_with_cancel_chosen_and_a_bare_enter_runs_nothing() {
    let (_t, mut app, spy) = env_with(snap());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    assert!(
        matches!(
            &app.dialog,
            Some((
                Dialog::Choice {
                    danger: true,
                    selected: 1,
                    ..
                },
                PendingAction::KillProcess { pid: 4242, .. }
            ))
        ),
        "the two-button question with Cancel chosen"
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(app.monitor.is_some());
    assert!(
        !app.monitor.as_ref().unwrap().busy(),
        "no worker was started"
    );
    assert!(spy.asked.lock().unwrap().is_empty(), "nothing ran");
}

#[test]
fn confirming_sends_the_kill_command_and_refreshes() {
    let (_t, mut app, spy) = env_with(snap());
    spy.answer("ps", Ok("Node 서버\n".into()));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    wait_status(&mut app, "no answer", |a| a.status.is_some());
    assert!(spy.ran("kill"));
    assert_eq!(
        spy.asked.lock().unwrap().last().unwrap(),
        &["kill", "-TERM", "4242"]
    );
    assert!(app.status.as_deref().unwrap().contains("4242"));
    // an error of the command shows in the status line
    spy.answer(
        "kill",
        Err(RunError::Failed(
            "kill: 4242: Operation not permitted".into(),
        )),
    );
    app.status = None;
    press(&mut app, KeyCode::F(8));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no error", |a| a.status.is_some());
    assert!(app.status.as_deref().unwrap().contains("not permitted"));
    let b = app.fail_box.waiting().next().expect("a box");
    assert!(b.details[0].contains("not permitted"), "{b:?}");
}

#[test]
fn pid_0_1_ourselves_and_unknown_ones_are_refused_without_a_question() {
    let me = std::process::id();
    let (_t, mut app, spy) = env_with(Snapshot {
        rows: vec![
            row(1, Some(1), "init"),
            row(2, Some(0), "kernel"),
            row(3, Some(me), "hdir"),
            row(4, None, ""),
        ],
        notes: vec![],
    });
    for _ in 0..4 {
        app.status = None;
        press(&mut app, KeyCode::F(8));
        assert!(app.dialog.is_none(), "no question");
        assert!(app.status.is_some(), "a reason");
        press(&mut app, KeyCode::Down);
    }
    assert!(spy.asked.lock().unwrap().is_empty());
}

#[test]
fn enter_moves_the_file_panel_to_the_working_folder_of_the_process() {
    let (t, mut app, spy) = env_with(snap());
    let dir = t.path().join("adir");
    spy.answer("lsof", Ok(format!("p100\nfcwd\nn{}\n", dir.display())));
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    // no room beside the files: it covers them
    cols(&mut app, 70, 24, 0, 70);
    app.tick();
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no move", |a| {
        crate::platform::same_dir(&a.panels[a.active].cwd, &dir)
    });
    assert!(app.monitor.is_none(), "the window closes on the way");
}

#[test]
fn a_working_folder_that_cannot_be_read_is_said_in_the_status_line() {
    let (_t, mut app, spy) = env_with(snap());
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Windows));
    app.tick();
    let here = app.panels[app.active].cwd.clone();
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no message", |a| a.status.is_some());
    assert!(crate::platform::same_dir(
        &app.panels[app.active].cwd,
        &here
    ));
}

#[test]
fn the_key_is_in_the_command_palette_and_can_be_remapped() {
    let (_t, mut app) = configured("[keys.bind]\nmonitor = [\"Ctrl+G\"]\n", Some("truecolor"));
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.monitor.is_some());
    assert_eq!(
        crate::palette::offer(Action::Monitor),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::Monitor));
}

#[test]
fn a_process_that_is_not_the_listed_one_any_more_is_not_ended() {
    let (_t, mut app, spy) = env_with(snap());
    // pid 4242 is somebody else now
    spy.answer("ps", Ok("bash\n".into()));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::F(8));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no answer", |a| a.status.is_some());
    assert!(!spy.ran("kill"), "no signal went");
    assert!(!app.status.as_deref().unwrap().is_empty());
    // gone: the same
    app.status = None;
    app.dismiss_failures(); // its box is read
    spy.answer("ps", Ok(String::new()));
    press(&mut app, KeyCode::F(8));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no answer", |a| a.status.is_some());
    assert!(!spy.ran("kill"));
}

#[test]
fn the_folder_goes_to_the_panel_that_asked_even_if_the_focus_moved_on() {
    let (t, mut app, spy) = env_with(snap());
    let dir = t.path().join("adir");
    spy.answer("lsof", Ok(format!("p100\nfcwd\nn{}\n", dir.display())));
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    app.tick();
    let other_before = app.panels[1].cwd.clone();
    assert_eq!(app.active, 0);
    press(&mut app, KeyCode::Enter);
    // the answer is not taken yet: the user switches panels meanwhile
    app.active = 1;
    wait_status(&mut app, "no move", |a| {
        crate::platform::same_dir(&a.panels[0].cwd, &dir)
    });
    assert!(crate::platform::same_dir(&app.panels[1].cwd, &other_before));
}

#[test]
fn a_remote_or_trash_panel_is_not_switched_to_a_local_folder() {
    // a remote panel stays on its server
    let (t, mut app, spy) = env_with(snap());
    let dir = t.path().join("adir");
    spy.answer("lsof", Ok(format!("p100\nfcwd\nn{}\n", dir.display())));
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    app.tick();
    let cmd = crate::testutil::FakeStreamCmd::new();
    app.panels[0].location = Location::Remote(cmd.session());
    app.panels[0].cwd = PathBuf::from("/srv");
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no message", |a| a.status.is_some());
    assert!(app.panels[0].location.is_remote(), "still on the server");
    assert_eq!(app.panels[0].cwd, PathBuf::from("/srv"));
    // a trash view is refused too (as the disk usage pane refuses to open there)
    let (t, mut app, spy) = env_with(snap());
    let dir = t.path().join("adir");
    spy.answer("lsof", Ok(format!("p100\nfcwd\nn{}\n", dir.display())));
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    app.tick();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    let here = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no message", |a| a.status.is_some());
    assert!(app.trash_views[0].is_some(), "the trash view stays");
    assert!(crate::platform::same_dir(&app.panels[0].cwd, &here));
}

#[test]
fn the_first_versions_name_of_the_key_in_a_config_still_binds_it() {
    let (_t, mut app) = configured("[keys.bind]\nports = [\"Ctrl+G\"]\n", Some("truecolor"));
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.monitor.is_some());
}

#[test]
fn a_new_pane_opens_on_the_overview_and_on_the_tab_it_had_last() {
    let (_t, mut app, _f) = fixture_trash();
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Overview);
    press(&mut app, KeyCode::Char(']'));
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Processes);
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_none());
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Processes);
    // the same when it is closed with its key
    press(&mut app, KeyCode::Char(']'));
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.monitor.is_none());
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Ports);
}

#[test]
fn the_overview_is_drawn_in_a_window_with_the_tab_in_the_title() {
    let (_t, mut app, _f) = fixture_trash();
    let (tx, rx) = crate::monitor::channel();
    let spy = Arc::new(Spy::default());
    let p = MonitorPane::with_parts(
        Worker::detached(rx),
        ports_pane(snap(), &spy, crate::ports::Platform::Linux),
        Tab::Overview,
    );
    app.monitor = Some(p);
    // nothing sampled yet: it says so
    let all = cols(&mut app, 100, 24, 0, 100);
    assert!(
        all.contains(crate::i18n::t("측정 중…", "measuring…")),
        "{all}"
    );
    tx.send(Sample {
        measured: true,
        cpu_total: 42.5,
        cpu_cores: vec![10.0, 20.0],
        mem_total: 8 << 30,
        mem_used: 2 << 30,
        procs: vec![proc(77, "gamma")],
        ..Sample::default()
    })
    .unwrap();
    app.tick();
    let all = cols(&mut app, 100, 24, 0, 100);
    assert!(
        all.contains("[개요]") || all.contains("[Overview]"),
        "{all}"
    );
    assert!(all.contains("42.5%") && all.contains("gamma"), "{all}");
}

#[test]
fn f8_in_the_process_list_asks_with_cancel_chosen_and_a_bare_enter_runs_nothing() {
    let (_t, mut app, spy, _tx) = procs_env(vec![proc(500, "alpha"), proc(600, "beta")]);
    press(&mut app, KeyCode::F(8));
    assert!(
        matches!(
            &app.dialog,
            Some((
                Dialog::Choice {
                    danger: true,
                    selected: 1,
                    ..
                },
                PendingAction::KillProcess { pid: 600, .. }
            ))
        ),
        "the busiest first, the two-button question with Cancel chosen"
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.monitor.is_some());
    assert!(
        !app.monitor.as_ref().unwrap().busy(),
        "no worker was started"
    );
    assert!(spy.asked.lock().unwrap().is_empty(), "nothing ran");
}

#[test]
fn confirming_in_the_process_list_rechecks_the_name_then_sends_the_signal() {
    let (_t, mut app, spy, _tx) = procs_env(vec![proc(500, "alpha"), proc(600, "beta")]);
    // 600 is somebody else now
    spy.answer("ps", Ok("bash\n".into()));
    press(&mut app, KeyCode::F(8));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no answer", |a| a.status.is_some());
    assert!(!spy.ran("kill"), "no signal for a reused pid");
    // the same process: the signal goes
    app.status = None;
    app.dismiss_failures(); // its box is read
    spy.answer("ps", Ok("beta\n".into()));
    press(&mut app, KeyCode::F(8));
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no answer", |a| a.status.is_some());
    assert_eq!(
        spy.asked.lock().unwrap().last().unwrap(),
        &["kill", "-TERM", "600"]
    );
}

#[test]
fn the_guarded_processes_in_the_list_are_refused_without_a_question() {
    let me = std::process::id();
    let (_t, mut app, spy, _tx) = procs_env(vec![proc(1, "init"), proc(me, "hdir")]);
    for _ in 0..2 {
        app.status = None;
        press(&mut app, KeyCode::F(8));
        assert!(app.dialog.is_none() && app.status.is_some());
        press(&mut app, KeyCode::Down);
    }
    assert!(spy.asked.lock().unwrap().is_empty());
}

#[test]
fn enter_in_the_process_list_moves_the_panel_that_asked() {
    let (t, mut app, spy, _tx) = procs_env(vec![proc(700, "alpha")]);
    let dir = t.path().join("adir");
    spy.answer("lsof", Ok(format!("p700\nfcwd\nn{}\n", dir.display())));
    let other_before = app.panels[1].cwd.clone();
    assert_eq!(app.active, 0);
    press(&mut app, KeyCode::Enter);
    // the answer is not taken yet: the user switches panels meanwhile
    app.active = 1;
    wait_status(&mut app, "no move", |a| {
        crate::platform::same_dir(&a.panels[0].cwd, &dir)
    });
    assert!(crate::platform::same_dir(&app.panels[1].cwd, &other_before));
    assert!(app.monitor.is_none(), "it stood over the panel that moved");
}

#[test]
fn closing_the_monitor_ends_its_sampling_thread() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Live(Arc<AtomicUsize>);
    impl crate::monitor::Sampler for Live {
        fn sample(&mut self, _procs: bool) -> Sample {
            Sample::default()
        }
    }
    impl Drop for Live {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let (_t, mut app, _f) = fixture_trash();
    let live = Arc::new(AtomicUsize::new(0));
    let l = Arc::clone(&live);
    let worker = Worker::spawn(
        move || {
            l.fetch_add(1, Ordering::SeqCst);
            Box::new(Live(l))
        },
        Duration::from_millis(5),
        true,
    );
    let spy = Arc::new(Spy::default());
    let p = MonitorPane::with_parts(
        worker,
        ports_pane(snap(), &spy, crate::ports::Platform::Linux),
        Tab::Overview,
    );
    app.monitor = Some(p);
    wait_status(&mut app, "no thread", |_| live.load(Ordering::SeqCst) == 1);
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_none());
    wait_status(&mut app, "thread still sampling", |_| {
        live.load(Ordering::SeqCst) == 0
    });
}

#[test]
fn a_process_without_a_name_is_refused_early_with_that_reason() {
    let (_t, mut app, spy, _tx) = procs_env(vec![proc(800, "")]);
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none(), "no question");
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains(crate::i18n::t("이름", "name")), "{said}");
    assert!(!said.contains(crate::i18n::t("다른 프로세스", "another process")));
    assert!(spy.asked.lock().unwrap().is_empty());
}

// ------------------------------------------------------- a server's monitor

mod remote_monitor {
    use super::*;
    use crate::remote::RemoteOs;
    use crate::testutil::{FakeCmd, code, fail, ok, session};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SAMPLE: &str = "\
@@hdir:cpu
cpu  1000 0 500 8000 0 0 0 0 0 0
cpu0 500 0 250 4000 0 0 0 0 0 0
@@hdir:mem
MemTotal:        8000000 kB
MemAvailable:    2000000 kB
SwapTotal:       0 kB
SwapFree:        0 kB
@@hdir:load
0.50 0.40 0.30 1/100 5
@@hdir:up
1000.00 2000.00
@@hdir:net
  eth0: 1000 1 0 0 0 0 0 0 2000 1 0 0 0 0 0 0
@@hdir:disk
Filesystem     1024-blocks      Used Available Capacity Mounted on
/dev/sda1         61255492  20000000  38112000      35% /
@@hdir:ps
    1  0.0 11420 root             systemd
 4242 12.5 524288 hun             Web Content
 4243  3.0  1000 hun             it's \"q\"
";

    /// A server that answers the sampling script with `SAMPLE`, the ports
    /// script with a listener and the kill script with `kill_code`.
    fn server(kill_code: i32) -> Arc<FakeCmd> {
        FakeCmd::new(move |argv| {
            let cmd = crate::testutil::remote_cmd(argv).unwrap_or_default();
            if cmd.contains("kill -TERM") {
                code(kill_code)
            } else if cmd.contains("@@hdir:uid") {
                ok(
                    "@@hdir:ss\ntcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=7,fd=3))\n@@hdir:uid\n0\n",
                )
            } else if cmd.contains("@@hdir:cpu") {
                ok(SAMPLE)
            } else {
                fail(1, "unexpected\n")
            }
        })
    }

    #[test]
    fn an_earlier_read_does_not_close_the_monitor_after_a_refused_move() {
        let cmd = server(0);
        let (t, mut app) = remote_app(&cmd);
        let spy = Arc::new(Spy::default());
        app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
        app.reload_panel(0, None);
        // refused: the panel is on a server by now
        app.panels[0].location = Location::Remote(session(Arc::clone(&cmd)));
        app.go_to_process_dir(0, t.path().to_path_buf());
        assert!(app.status.is_some() && app.window_jump.is_none());
        wait_status(&mut app, "still reading", |a| a.panels[0].loading.is_none());
        assert!(app.monitor.is_some());
    }

    fn remote_app(cmd: &Arc<FakeCmd>) -> (TempDir, App) {
        let (t, mut app, _f) = fixture_trash();
        app.panels[0].location = Location::Remote(session(Arc::clone(cmd)));
        app.panels[0].cwd = PathBuf::from("/srv");
        (t, app)
    }

    fn has_data(a: &App) -> bool {
        a.monitor
            .as_ref()
            .and_then(|p| p.snapshot())
            .is_some_and(|s| s.mem_total > 0)
    }

    #[test]
    fn alt_m_on_a_server_panel_shows_that_servers_numbers_not_ours() {
        let cmd = server(0);
        let (_t, mut app) = remote_app(&cmd);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        assert_eq!(app.monitor.as_ref().unwrap().host(), Some("prod"));
        wait_status(&mut app, "no sample", has_data);
        let s = app.monitor.as_ref().unwrap().snapshot().unwrap();
        assert_eq!(s.mem_total, 8000000 * 1024, "the server's, not this Mac's");
        assert_eq!(s.procs.len(), 3);
        let screen = cols(&mut app, 100, 30, 0, 100);
        assert!(screen.contains("@prod"), "{screen}");
        assert!(screen.contains("Load 0.50"), "{screen}");
        let sent = cmd.remote_cmds();
        assert!(sent.iter().all(|c| c.starts_with("sh -c '")), "{sent:?}");
        assert!(sent[0].contains("/proc/stat"));
        // closing it is the same key
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        assert!(app.monitor.is_none());
    }

    #[test]
    fn a_servers_monitor_beside_a_local_panel_says_whose_it_is() {
        let cmd = server(0);
        let (t, mut app) = remote_app(&cmd);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        // the panel left the server; there is a folder of that name here too
        app.panels[0].location = Location::Local;
        app.panels[0].cwd = t.path().to_path_buf();
        app.go_to_process_dir(0, t.path().join("adir"));
        assert!(app.panels[0].loading.is_none() && app.window_jump.is_none());
        assert!(app.status.take().is_some());
        app.ask_kill(4242, "nginx", None);
        let screen = cols(&mut app, 100, 30, 0, 100);
        assert!(screen.contains("서버 prod"), "{screen}");
    }

    #[test]
    fn a_local_panel_still_opens_this_computers_monitor() {
        let (_t, mut app, _f) = fixture_trash();
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        assert_eq!(app.monitor.as_ref().unwrap().host(), None);
    }

    #[test]
    fn f8_in_the_servers_process_list_sends_the_checked_kill_script() {
        let cmd = server(0);
        let (_t, mut app) = remote_app(&cmd);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "no sample", has_data);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        // sorted by CPU: 4242 first
        assert_eq!(app.monitor.as_ref().unwrap().shown_pids()[0], 4242);
        press(&mut app, KeyCode::F(8));
        assert!(
            matches!(
                &app.dialog,
                Some((_, PendingAction::KillProcess { pid: 4242, name })) if name == "Web Content"
            ),
            "the question comes first"
        );
        assert!(!cmd.remote_cmds().iter().any(|c| c.contains("kill -TERM")));
        later(&mut app);
        press(&mut app, KeyCode::Left);
        later(&mut app);
        press(&mut app, KeyCode::Enter);
        wait_status(&mut app, "no answer", |a| a.status.is_some());
        let kills: Vec<String> = cmd
            .remote_cmds()
            .into_iter()
            .filter(|c| c.contains("kill -TERM"))
            .collect();
        assert_eq!(kills.len(), 1, "{kills:?}");
        assert_eq!(
            kills[0].as_bytes(),
            crate::ports_remote::kill_cmd(4242, "Web Content").as_slice()
        );
        assert!(app.status.as_deref().unwrap().contains("4242"));
    }

    #[test]
    fn a_process_that_changed_is_not_ended_and_the_status_says_so() {
        let cmd = FakeCmd::new(|argv| {
            let c = crate::testutil::remote_cmd(argv).unwrap_or_default();
            if c.contains("kill -TERM") {
                let mut o = ok("bash");
                o.code = Some(crate::ports_remote::KILL_CHANGED);
                o
            } else {
                ok(SAMPLE)
            }
        });
        let (_t, mut app) = remote_app(&cmd);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "no sample", has_data);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::F(8));
        later(&mut app);
        press(&mut app, KeyCode::Left);
        later(&mut app);
        press(&mut app, KeyCode::Enter);
        wait_status(&mut app, "no answer", |a| a.status.is_some());
        let st = app.status.as_deref().unwrap();
        assert!(st.contains("bash") && st.contains("4242"), "{st}");
    }

    #[test]
    fn the_ports_tab_asks_the_server_once_on_entering() {
        let cmd = server(0);
        let (_t, mut app) = remote_app(&cmd);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "no sample", has_data);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        wait_status(&mut app, "no ports", |a| {
            a.monitor.as_ref().unwrap().ports().shown().len() == 1
        });
        let ports = app.monitor.as_ref().unwrap().ports().shown()[0].clone();
        assert_eq!((ports.port, ports.pid), (22, Some(7)));
        let asked = cmd
            .remote_cmds()
            .iter()
            .filter(|c| c.contains("@@hdir:uid"))
            .count();
        assert_eq!(asked, 1);
    }

    #[test]
    fn the_connections_tab_asks_the_server_once_on_entering() {
        let cmd = FakeCmd::new(|argv| {
            let c = crate::testutil::remote_cmd(argv).unwrap_or_default();
            if c.contains("ss -tunp") {
                ok(
                    "@@hdir:ss\ntcp ESTAB 0 0 192.0.2.23:22 198.51.100.4:5000 users:((\"sshd\",pid=7,fd=3))\n@@hdir:uid\n0\n",
                )
            } else {
                ok(SAMPLE)
            }
        });
        let (_t, mut app) = remote_app(&cmd);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "no sample", has_data);
        press(&mut app, KeyCode::Char('['));
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Connections);
        wait_status(&mut app, "no connections", |a| {
            a.monitor.as_ref().unwrap().conns().shown().len() == 1
        });
        let row = app.monitor.as_ref().unwrap().conns().shown()[0].clone();
        assert_eq!(row.peer.unwrap().addr, "198.51.100.4");
        let asked = cmd
            .remote_cmds()
            .iter()
            .filter(|c| c.contains("ss -tunp"))
            .count();
        assert_eq!(asked, 1);
    }

    #[test]
    fn a_failing_server_keeps_the_last_data_and_shows_the_error() {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = Arc::clone(&n);
        let cmd = FakeCmd::new(move |_| match n2.fetch_add(1, Ordering::SeqCst) {
            0 => ok(SAMPLE),
            1 => fail(
                255,
                "ssh: connect to host prod-web port 22: Connection refused\n",
            ),
            _ => ok(SAMPLE),
        });
        let (_t, mut app) = remote_app(&cmd);
        let pane = MonitorPane::open_remote_every(
            session(Arc::clone(&cmd)),
            Tab::Overview,
            Duration::from_millis(30),
        );
        app.monitor = Some(pane);
        wait_status(&mut app, "no error", |a| {
            a.monitor.as_ref().unwrap().stale_error().is_some()
        });
        assert!(has_data(&app), "the data stays");
        let screen = cols(&mut app, 100, 30, 0, 100);
        assert!(screen.contains("Load 0.50"), "{screen}");
        // it recovers on the next tick
        wait_status(&mut app, "no recovery", |a| {
            a.monitor.as_ref().unwrap().stale_error().is_none()
        });
        assert!(has_data(&app));
    }

    #[test]
    fn other_os_names_are_sampled_too() {
        let cmd = server(0);
        let (_t, mut app) = remote_app(&cmd);
        let mut sess = session(Arc::clone(&cmd));
        Arc::get_mut(&mut sess).unwrap().os = RemoteOs::Other("SunOS".into());
        app.panels[0].location = Location::Remote(sess);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "no sample", has_data);
        assert!(cmd.remote_cmds()[0].contains("[ -r /proc/stat ]"));
    }
}

#[test]
fn a_folder_that_cannot_be_entered_keeps_the_monitor_open_with_the_reason() {
    let (t, mut app, spy) = env_with(snap());
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    let here = app.panels[0].cwd.clone();
    // the folder is gone between the lookup and the move
    app.go_to_process_dir(0, t.path().join("gone"));
    wait_status(&mut app, "no message", |a| {
        a.status.is_some() && a.panels[0].loading.is_none()
    });
    assert_eq!(app.panels[0].cwd, here);
    assert!(app.monitor.is_some(), "a refused move keeps the window");
}

#[test]
fn a_monitor_closed_by_hand_forgets_the_jump() {
    let (t, mut app, spy) = env_with(snap());
    fs::create_dir(t.path().join("there")).unwrap();
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    app.go_to_process_dir(0, t.path().join("there"));
    assert!(app.window_jump.is_some(), "the panel is reading");
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_none());
    assert!(app.window_jump.is_none());
}

// ---- the network tab (HDIR-394)

/// The monitor on the network tab, fed with documentation addresses.
fn net_env() -> (TempDir, App) {
    let (t, mut app, spy) = env_with(snap());
    let net = crate::netinfo_view::NetPane::new(Box::new(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(crate::netinfo_view::tests::sample())).unwrap();
        rx
    }));
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac).with_net(net));
    // past the connections
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Connections);
    press(&mut app, KeyCode::Char(']'));
    app.tick();
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Network);
    (t, app)
}

#[test]
fn enter_twice_on_the_network_tab_copies_the_address() {
    let (_t, mut app) = net_env();
    // no command of this computer: the terminal gets the text
    app.clip_env.ssh = true;
    press(&mut app, KeyCode::Enter);
    assert!(app.osc_out.is_empty());
    press(&mut app, KeyCode::Enter);
    let want = crate::clipboard::emit(b"192.0.2.23", crate::clipboard::Wrap::Plain).unwrap();
    assert_eq!(app.osc_out.back(), Some(&want));
    let status = app.status.clone().unwrap();
    assert!(status.contains("192.0.2.23"), "{status}");
    assert!(app.monitor.is_some());
}

// ---- the system info tab (HDIR-539)

fn sysinfo_env() -> (TempDir, App) {
    use crate::sysinfo_tab::{DiskEntry, DiskStatus, Section, SysInfo, SysInfoMsg, SysInfoRow};
    let (t, mut app, spy) = env_with(snap());
    let sysinfo = crate::sysinfo_view::SysInfoPane::new(Box::new(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(SysInfoMsg::Base(Ok(SysInfo {
            rows: vec![
                SysInfoRow::new(Section::HostOs, "호스트명", "Hostname", "srv-demo"),
                SysInfoRow::new(Section::Cpu, "모델", "Model", "ExampleCPU 8-Core"),
                SysInfoRow::new(Section::Runtime, "사용자", "User", "tester"),
            ],
            disks: DiskStatus::Ready(vec![DiskEntry {
                mount: "/".into(),
                source: "/dev/vda1".into(),
                fs_type: "ext4".into(),
                used: 10 << 30,
                total: 50 << 30,
            }]),
            clock: None,
            notes: Vec::new(),
        })));
        rx
    }));
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac).with_sysinfo(sysinfo));
    // Ports -> Processes -> SystemInfo
    for _ in 0..2 {
        press(&mut app, KeyCode::Char('['));
    }
    app.tick();
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::SystemInfo);
    (t, app)
}

#[test]
fn y_on_the_system_info_tab_copies_quietly_without_echoing_value() {
    let (_t, mut app) = sysinfo_env();
    app.clip_env.ssh = true;
    press(&mut app, KeyCode::Char('y'));
    let want = crate::clipboard::emit(b"srv-demo", crate::clipboard::Wrap::Plain).unwrap();
    assert_eq!(app.osc_out.back(), Some(&want));
    let status = app.status.clone().unwrap();
    assert!(
        !status.contains("srv-demo"),
        "quiet copy must not repeat the value in status: {status}"
    );
    assert!(app.monitor.is_some());
}

#[test]
fn system_info_tab_filter_and_esc_close_order() {
    let (_t, mut app) = sysinfo_env();
    press(&mut app, KeyCode::Char('/'));
    for c in "examplecpu".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.monitor.as_ref().unwrap().sysinfo().filter(),
        "examplecpu"
    );
    // first Esc clears the filter, monitor stays open
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_some());
    assert!(app.monitor.as_ref().unwrap().sysinfo().filter().is_empty());
    // second Esc closes the monitor
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_none());
}

#[test]
fn hangul_on_the_system_info_tab_command_keys_is_told_and_in_filter_is_text() {
    let (_t, mut app) = sysinfo_env();
    app.palette_paste_gap = Duration::ZERO;
    // `ㄱ` sits on `r`
    press(&mut app, KeyCode::Char('ㄱ'));
    assert!(app.hangul_notice.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_some());
    // in filter, Hangul is typed as text
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('ㄱ'));
    assert!(app.hangul_notice.is_none());
    assert_eq!(app.monitor.as_ref().unwrap().sysinfo().filter(), "ㄱ");
}

#[test]
fn hangul_on_the_network_tabs_command_keys_is_told_and_in_the_filter_is_text() {
    let (_t, mut app) = net_env();
    // a key right after the box is not taken for the rest of a paste
    app.palette_paste_gap = Duration::ZERO;
    // `ㄱ` sits on `r`
    press(&mut app, KeyCode::Char('ㄱ'));
    assert!(app.hangul_notice.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_some());
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('ㄱ'));
    assert!(app.hangul_notice.is_none());
    assert_eq!(app.monitor.as_ref().unwrap().net().filter(), "ㄱ");
    press(&mut app, KeyCode::Esc);
    // nothing is typed into the box of values
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('ㅁ'));
    assert!(app.hangul_notice.is_some());
}

// ---- quitting stops a server's monitor (HDIR-371)

use super::docker_pane::{Stall, UNHURRIED, server_of};
use crate::session::{Cmd, CmdOutput};
use std::ffi::OsString;
use std::sync::atomic::AtomicBool;

#[test]
fn quitting_waits_until_the_ssh_of_a_servers_sampler_is_stopped() {
    // the window open at the quit, and one closed just before it
    for close_first in [false, true] {
        let stall = Arc::new(Stall::default());
        let (_t, mut app, _f) = fixture_trash();
        app.reader_stop = UNHURRIED;
        app.panels[0].location = Location::Remote(stall.server());
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "the sample runs", |_| stall.started() == 1);
        if close_first {
            press_mods(&mut app, KeyCode::Char('m'), ALT);
            assert!(app.monitor.is_none());
        }
        app.terminate();
        let start = Instant::now();
        app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
        let took = start.elapsed();
        assert_eq!(stall.ended(), 1, "closed first: {close_first}");
        assert!(took < UNHURRIED, "{took:?}");
    }
}

/// A server that answers a sample at once and holds the list of ports until
/// it is cancelled, so that only the ports thread can keep quitting waiting.
struct PortsStall(Arc<Stall>);

impl Cmd for PortsStall {
    // (only the cancellable reads are held)
    fn run(&self, _: &[OsString]) -> CmdOutput {
        CmdOutput {
            code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
    fn run_cancellable(&self, argv: &[OsString], cancel: &AtomicBool) -> CmdOutput {
        let sample = argv.iter().any(|a| {
            a.to_string_lossy()
                .contains(&format!("{}cpu", crate::monitor_remote::SECTION))
        });
        if sample {
            return CmdOutput {
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
        }
        self.0.until_cancelled(cancel, Duration::from_millis(300))
    }
    fn stop_grace(&self) -> Duration {
        Duration::from_secs(30)
    }
}

#[test]
fn quitting_waits_until_the_ssh_of_a_servers_ports_list_is_stopped() {
    for close_first in [false, true] {
        let stall = Arc::new(Stall::default());
        let (_t, mut app, _f) = fixture_trash();
        app.reader_stop = UNHURRIED;
        app.panels[0].location =
            Location::Remote(server_of(Arc::new(PortsStall(Arc::clone(&stall)))));
        app.monitor_tab = Tab::Ports;
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "the list runs", |_| stall.started() == 1);
        if close_first {
            press_mods(&mut app, KeyCode::Char('m'), ALT);
            assert!(app.monitor.is_none());
        }
        app.terminate();
        let start = Instant::now();
        app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
        let took = start.elapsed();
        assert_eq!(stall.ended(), 1, "closed first: {close_first}");
        assert!(took < UNHURRIED, "{took:?}");
    }
}

#[test]
fn quitting_waits_until_the_ssh_of_a_servers_network_list_is_stopped() {
    for close_first in [false, true] {
        let stall = Arc::new(Stall::default());
        let (_t, mut app, _f) = fixture_trash();
        app.reader_stop = UNHURRIED;
        app.panels[0].location =
            Location::Remote(server_of(Arc::new(PortsStall(Arc::clone(&stall)))));
        app.monitor_tab = Tab::Network;
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        wait_status(&mut app, "the list runs", |_| stall.started() == 1);
        if close_first {
            press_mods(&mut app, KeyCode::Char('m'), ALT);
            assert!(app.monitor.is_none());
        }
        app.terminate();
        let start = Instant::now();
        app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
        let took = start.elapsed();
        assert_eq!(stall.ended(), 1, "closed first: {close_first}");
        assert!(took < UNHURRIED, "{took:?}");
    }
}

#[test]
fn quitting_waits_until_the_ssh_of_a_servers_sysinfo_is_stopped() {
    for close_first in [false, true] {
        let stall = Arc::new(Stall::default());
        let (_t, mut app, _f) = fixture_trash();
        app.reader_stop = UNHURRIED;
        app.panels[0].location =
            Location::Remote(server_of(Arc::new(PortsStall(Arc::clone(&stall)))));
        app.monitor_tab = Tab::SystemInfo;
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        // base and disk workers both run over ssh
        wait_status(&mut app, "the sysinfo runs", |_| stall.started() == 2);
        if close_first {
            press_mods(&mut app, KeyCode::Char('m'), ALT);
            assert!(app.monitor.is_none());
        }
        app.terminate();
        let start = Instant::now();
        app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
        let took = start.elapsed();
        assert_eq!(stall.ended(), 2, "closed first: {close_first}");
        assert!(took < UNHURRIED, "{took:?}");
    }
}

#[test]
fn hangul_on_the_connections_tabs_command_keys_is_told_and_in_the_filter_is_text() {
    let (_t, mut app, spy) = env_with(snap());
    app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.monitor.as_ref().unwrap().tab(), Tab::Connections);
    app.palette_paste_gap = Duration::ZERO;
    press(&mut app, KeyCode::Char('ㄱ'));
    assert!(app.hangul_notice.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.monitor.is_some());
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('ㄱ'));
    assert!(app.hangul_notice.is_none());
    assert_eq!(app.monitor.as_ref().unwrap().conns().filter(), "ㄱ");
}

/// HDIR-412: the monitor stands in the other panel's place.
mod beside {
    use super::*;

    /// The monitor over 120x30, as Alt+M opens it, with one sample.
    fn env() -> (TempDir, App, crate::coalesce::Sender<Sample>) {
        let (t, app, _spy, tx) = procs_env(vec![proc(500, "alpha"), proc(600, "beta")]);
        let mut app = app;
        app.settings.confirm_quit = true;
        cols(&mut app, 120, 30, 0, 120);
        (t, app, tx)
    }

    fn left(app: &mut App) -> String {
        cols(app, 120, 30, 0, 60)
    }

    fn right(app: &mut App) -> String {
        cols(app, 120, 30, 60, 120)
    }

    #[test]
    fn it_takes_the_other_panels_half_and_gives_it_back() {
        let (_t, mut app, _tx) = env();
        for mode in [Mode::Classic, Mode::Dev] {
            app.mode = mode;
            assert!(!app.tool_full());
            let files = left(&mut app);
            assert!(
                files.contains("adir") && !files.contains("alpha"),
                "{files}"
            );
            let pane = right(&mut app);
            assert!(pane.contains("alpha") && !pane.contains("adir"), "{pane}");
        }
        app.mode = Mode::Classic;
        assert!(right(&mut app).lines().nth(1).unwrap().contains("모니터"));
        // the right panel is the active one: it stands at the left
        app.active = 1;
        assert!(left(&mut app).contains("alpha") && right(&mut app).contains("adir"));
        app.active = 0;
        press(&mut app, KeyCode::Esc);
        assert!(app.monitor.is_none());
        assert!(right(&mut app).contains("adir"));
    }

    #[test]
    fn tab_and_the_arrows_go_between_it_and_the_files() {
        let (_t, mut app, _tx) = env();
        assert!(app.monitor_takes_keys(), "it opens with the keys");
        let pane = right(&mut app).replace("Tab:", "Tab ");
        assert!(pane.contains("Tab 파일"), "{pane}");
        for (out, back) in [
            (KeyCode::Tab, KeyCode::Tab),
            (KeyCode::Left, KeyCode::Right),
        ] {
            press(&mut app, out);
            assert!(!app.monitor_takes_keys() && app.active == 0, "{out:?}");
            let at = app.panels[0].cursor;
            press(&mut app, KeyCode::Down);
            assert_ne!(app.panels[0].cursor, at, "the files' key");
            app.panels[0].cursor = at;
            let pane = right(&mut app);
            assert!(
                pane.contains("alpha") && pane.contains("Tab 모니터 창으로"),
                "{pane}"
            );
            assert!(app.calm(), "a question may open");
            press(&mut app, back);
            assert!(app.monitor_takes_keys() && app.active == 0, "{back:?}");
        }
    }

    #[test]
    fn a_filter_ends_with_tab_and_stays() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('b'));
        press(&mut app, KeyCode::Tab);
        assert!(!app.monitor_takes_keys());
        assert!(!app.monitor.as_ref().unwrap().typing_now());
        let pane = right(&mut app);
        assert!(pane.contains("beta") && !pane.contains("alpha"), "{pane}");
    }

    #[test]
    fn q_on_the_files_closes_it_and_not_hdir() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        assert!(right(&mut app).contains("q 닫기"));
        press(&mut app, KeyCode::Char('q'));
        assert!(app.monitor.is_none() && app.dialog.is_none() && app.running);
        press(&mut app, KeyCode::Char('q'));
        assert!(
            app.dialog.is_some(),
            "with nothing beside it is the quit key"
        );
        // F10 is hdir's own from the files
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(10));
        assert!(app.monitor.is_some() && app.dialog.is_some());
    }

    #[test]
    fn no_key_on_the_files_ends_a_process() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        for key in [KeyCode::Char('!'), KeyCode::F(8), KeyCode::Delete] {
            press(&mut app, key);
            let kill = matches!(app.dialog, Some((_, PendingAction::KillProcess { .. })));
            assert!(!kill, "{key:?}");
            // (nothing is answered: the question of the files goes)
            app.dialog = None;
        }
    }

    #[test]
    fn a_shell_opened_beside_the_files_takes_its_place() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char(';'));
        assert!(app.monitor.is_none(), "it would come up behind it later");
        assert!(app.shell_takes_keys());
        app.end_shell();
        // refused where no shell can be: the monitor stays
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        let list = crate::feed::ListSession::new(PathBuf::new(), "a".into(), false, None);
        app.panels[0].location = Location::List(Arc::new(list));
        app.toggle_shell();
        assert!(app.monitor.is_some() && !app.shell_takes_keys());
    }

    #[test]
    fn its_key_from_the_files_goes_to_it_and_from_it_closes_it() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        assert!(app.monitor_takes_keys());
        press_mods(&mut app, KeyCode::Char('m'), ALT);
        assert!(app.monitor.is_none());
    }

    #[test]
    fn full_and_where_there_is_no_room_it_covers_the_panels_with_the_keys() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Char('f'));
        assert!(app.tool_full() && !left(&mut app).contains("adir"));
        press(&mut app, KeyCode::Tab);
        assert!(app.monitor_takes_keys(), "nothing is beside it");
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Tab);
        assert!(!app.monitor_takes_keys());
        // the window got narrow: there is only it, so the keys are its own
        let all = cols(&mut app, 70, 24, 0, 70);
        assert!(all.contains("alpha") && !all.contains("adir"), "{all}");
        assert!(app.monitor_takes_keys());
        press(&mut app, KeyCode::Esc);
        assert!(app.monitor.is_none());
    }

    #[test]
    fn esc_goes_back_from_full_screen_to_its_place_first() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Esc);
        assert!(app.tool_beside().is_some() && app.monitor_takes_keys());
        // `q` and its key close it from anywhere
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Char('q'));
        assert!(app.monitor.is_none() && app.dialog.is_none());
        // no place beside the files: it closes at once
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Char('f'));
        app.toggle_panel_count();
        press(&mut app, KeyCode::Esc);
        assert!(app.monitor.is_none());
    }

    #[test]
    fn an_enter_behind_the_letter_ends_no_process() {
        for c in ['d', '!'] {
            let (_t, mut app, spy, _tx) = procs_env(vec![proc(500, "alpha")]);
            cols(&mut app, 120, 30, 0, 120);
            press(&mut app, KeyCode::Char(c));
            assert!(
                matches!(
                    app.dialog,
                    Some((_, PendingAction::KillProcess { pid: 500, .. }))
                ),
                "{c}"
            );
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_none(), "{c}: cancelled");
            for _ in 0..20 {
                app.tick();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!spy.ran("kill"), "{c}");
        }
    }

    #[test]
    fn with_one_panel_it_is_a_window_over_it_as_before() {
        let (_t, mut app, _tx) = env();
        app.toggle_panel_count();
        assert!(app.one_panel());
        let all = cols(&mut app, 120, 30, 0, 120);
        assert!(all.contains("alpha") && app.monitor_takes_keys(), "{all}");
        press(&mut app, KeyCode::Tab);
        assert!(app.monitor_takes_keys());
    }

    #[test]
    fn the_folder_of_a_process_opens_beside_it() {
        let (t, mut app, spy) = env_with(snap());
        let dir = t.path().join("adir");
        spy.answer("lsof", Ok(format!("p100\nfcwd\nn{}\n", dir.display())));
        app.monitor = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
        cols(&mut app, 120, 30, 0, 120);
        app.tick();
        press(&mut app, KeyCode::Enter);
        wait_status(&mut app, "no move", |a| {
            crate::platform::same_dir(&a.panels[0].cwd, &dir)
        });
        assert!(app.monitor.is_some() && !app.monitor_takes_keys());
    }

    #[test]
    fn the_info_column_and_the_quick_view_make_way() {
        let (_t, mut app, _tx) = env();
        app.third_override = Some(true);
        app.quick_view = true;
        let all = cols(&mut app, 200, 30, 0, 200);
        assert!(!all.contains("┌ 명령") && !app.quick_live(), "{all}");
        press(&mut app, KeyCode::Esc);
        assert!(cols(&mut app, 200, 30, 0, 200).contains("┌ 명령"));
        assert!(app.quick_live());
    }

    #[test]
    fn a_log_or_a_window_opened_from_the_files_takes_its_place() {
        let (_t, mut app, _tx) = env();
        press(&mut app, KeyCode::Tab);
        app.panel_action(Action::DiskUsage);
        assert!(app.monitor.is_none() && app.du.is_some());
    }

    #[test]
    fn in_half_of_a_small_screen_the_name_has_the_place_of_the_user() {
        let long = "a-long-name";
        let (_t, mut app, _spy, _tx) = procs_env(vec![proc(500, long)]);
        let small = cols(&mut app, 80, 24, 40, 80);
        assert!(small.contains(long) && !small.contains("USER"), "{small}");
        let wide = cols(&mut app, 120, 30, 60, 120);
        assert!(wide.contains(long) && wide.contains("USER"), "{wide}");
    }

    #[test]
    fn every_tab_fits_the_half_of_the_smallest_screen() {
        for tab in [
            Tab::Overview,
            Tab::Processes,
            Tab::Ports,
            Tab::Connections,
            Tab::Network,
            Tab::SystemInfo,
        ] {
            let (_t, mut app, _tx) = env();
            while app.monitor.as_ref().unwrap().tab() != tab {
                press(&mut app, KeyCode::Char(']'));
            }
            for active in [0, 1] {
                app.active = active;
                let all = cols(&mut app, 80, 24, 0, 80);
                assert!(
                    app.tool_beside().is_some() && all.contains("adir"),
                    "{tab:?}\n{all}"
                );
                assert!(all.contains(tab.label()), "{tab:?}\n{all}");
            }
        }
    }
}

#[test]
fn the_mouse_goes_to_a_row_of_the_monitor_and_brings_the_keys() {
    let procs = || (0..5).map(|n| proc(500 + n, "p")).collect();
    // over the panels
    let (_t, mut app, _spy, _tx) = procs_env(procs());
    app.monitor.as_mut().unwrap().full = true;
    super::mouse::rows_take_the_cursor(&mut app, 5);
    // beside the files, which have the keys
    let (_t, mut app, _spy, _tx) = procs_env(procs());
    app.mono = super::job_window::fake_mono;
    draw_app(&mut app, 100, 24);
    app.leave_tool();
    assert!(!app.monitor_takes_keys());
    let was = (app.active, app.panels[0].cursor);
    super::mouse::rows_take_the_cursor(&mut app, 5);
    assert!(app.monitor_takes_keys());
    assert_eq!((app.active, app.panels[0].cursor), was);
    // the wheel alone does not bring them
    app.leave_tool();
    let line = *app.mouse.spots.lines().last().unwrap();
    super::mouse::wheel(&mut app, line.x + 1, line.y, false);
    assert!(!app.monitor_takes_keys());
    draw_app(&mut app, 100, 24);
    let at = app.mouse.spots.at(line.x, line.y);
    assert_eq!(at, Some((&crate::spots::Spot::Line { steps: 1 }, 0)));
    // the ports and the network tab, and the box of its values
    let (_t, mut app, _spy) = env_with(snap());
    app.monitor.as_mut().unwrap().full = true;
    super::mouse::rows_take_the_cursor(&mut app, 2);
    let (_t, mut app) = net_env();
    app.monitor.as_mut().unwrap().full = true;
    super::mouse::rows_take_the_cursor(&mut app, 2);
    press(&mut app, KeyCode::Home);
    let behind = app.mouse.spots.lines();
    press(&mut app, KeyCode::Enter);
    super::mouse::rows_take_the_cursor(&mut app, 2);
    // the rows beside the box are not pressed: its cursor stays
    let at = |app: &App| {
        let lines = app.mouse.spots.lines();
        let here = |r: &&ratatui::layout::Rect| {
            let steps = crate::spots::Spot::Line { steps: 0 };
            app.mouse
                .spots
                .at(r.x, r.y)
                .is_some_and(|(s, _)| *s == steps)
        };
        lines.iter().find(here).map(|r| r.y)
    };
    let was = at(&app);
    assert!(was.is_some());
    for row in behind {
        super::mouse::click_unseen(&mut app, (row.x + 1, row.y));
        draw_app(&mut app, 100, 24);
        assert_eq!(at(&app), was, "{row:?}");
        super::job_window::advance(1000);
    }
}

// ------------------------------- OS updates and folder sizes (HDIR-560/561)

use crate::app::monitor_glue::MonitorChecks;
use crate::folder_sizes::{Folder, Sizes};
use crate::monitor_extra::{Extra, UpdateJob, Updates};
use crate::os_updates::Found;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The app's monitor with `job` as the vendor's check: nothing real is asked.
fn checked_env(job: UpdateJob) -> (TempDir, App) {
    let (t, mut app, _f) = fixture_trash();
    app.monitor_checks = Some(MonitorChecks {
        memory: Default::default(),
        make: Arc::new(move |_| {
            let none = Sizes {
                trash: Folder::Missing,
                downloads: Folder::Missing,
            };
            Extra::new(
                Updates::Asked(Arc::clone(&job)),
                Arc::new(move |_: &AtomicBool| none.clone()),
            )
        }),
    });
    app.monitor_tab = Tab::Overview;
    (t, app)
}

fn counting_job() -> (UpdateJob, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let job: UpdateJob = Arc::new(move |_: &AtomicBool| {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(Found {
            count: 1,
            security: Some(0),
            index: None,
        })
    });
    (job, calls)
}

fn until(app: &mut App, what: &str, ok: impl Fn() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn press_u(app: &mut App) -> Option<String> {
    app.status = None;
    app.handle_monitor_key(key(KeyCode::Char('u'), KeyEventKind::Press));
    app.status.clone()
}

#[test]
fn in_the_offline_mode_the_monitor_s_key_asks_no_vendor() {
    let (job, calls) = counting_job();
    let (_t, mut app) = checked_env(job);
    app.settings.offline = true;
    app.toggle_monitor_of(None);
    let said = press_u(&mut app).expect("why not");
    assert!(said.contains("offline_mode"), "{said}");
    // (time for a worker that should not be there)
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn turning_the_offline_mode_on_stops_the_check_that_runs() {
    let started = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));
    let (go, end) = (Arc::clone(&started), Arc::clone(&stopped));
    let slow: UpdateJob = Arc::new(move |c: &AtomicBool| {
        go.fetch_add(1, Ordering::SeqCst);
        let began = Instant::now();
        while !c.load(Ordering::SeqCst) && began.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(2));
        }
        if c.load(Ordering::SeqCst) {
            end.fetch_add(1, Ordering::SeqCst);
        }
        Err("stopped".into())
    });
    let (_t, mut app) = checked_env(slow);
    app.toggle_monitor_of(None);
    assert_eq!(press_u(&mut app), None);
    until(&mut app, "started", || started.load(Ordering::SeqCst) == 1);
    app.settings.offline = true;
    app.settle_offline();
    until(&mut app, "stopped", || stopped.load(Ordering::SeqCst) == 1);
}

#[test]
fn each_server_has_its_own_remembered_answer() {
    let (job, calls) = counting_job();
    let (_t, mut app) = checked_env(job);
    let cmd = crate::testutil::FakeStreamCmd::new();
    let (one, two) = (cmd.session_at("one"), cmd.session_at("two"));
    let open = |app: &mut App, s: &Arc<RemoteSession>| {
        app.toggle_monitor_of(Some(Arc::clone(s)));
        assert!(app.monitor.is_some());
    };
    let close = |app: &mut App| {
        app.handle_monitor_key(key(KeyCode::Esc, KeyEventKind::Press));
        assert!(app.monitor.is_none());
    };
    let remembered = |app: &App| {
        let checks = app.monitor_checks.as_ref().unwrap();
        checks.memory.lock().unwrap().len()
    };
    for (n, server) in [&one, &two].into_iter().enumerate() {
        open(&mut app, server);
        press_u(&mut app);
        let start = Instant::now();
        while remembered(&app) <= n {
            assert!(start.elapsed() < Duration::from_secs(10), "server {n}");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        close(&mut app);
    }
    assert_eq!(remembered(&app), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_server_with_sftp_only_is_never_checked() {
    let fs = crate::sftp_fake::FakeFs::new("/C:/Users/x", &[]);
    let cmd = crate::testutil::FakeCmd::new(|_| crate::testutil::ok(""));
    let session = crate::testutil::sftp_session(cmd, &fs);
    let mut extra = (MonitorChecks::real().make)(Some(&session));
    let why = extra.ask().expect("it cannot be learnt");
    assert!(why.contains("sh"), "{why}");
}

#[test]
fn until_the_settings_are_read_the_monitor_asks_no_vendor() {
    let (job, calls) = counting_job();
    let (_t, mut app) = checked_env(job);
    app.start.settings = true;
    app.toggle_monitor_of(None);
    let said = press_u(&mut app).expect("why not");
    assert!(said.contains("설정") || said.contains("settings"), "{said}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // they came
    app.start.settings = false;
    app.settle_offline();
    assert_eq!(press_u(&mut app), None);
    until(&mut app, "asked", || calls.load(Ordering::SeqCst) == 1);
}
