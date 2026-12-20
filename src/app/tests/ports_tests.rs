//! Alt+M: the listening ports pane in the app.

use super::*;
use crate::follow_src::Follower;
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

fn pane(snap: Snapshot, spy: &Arc<Spy>, platform: crate::ports::Platform) -> PortsPane {
    let mut p = PortsPane::with_source(
        Box::new(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(snap.clone()).unwrap();
            rx
        }),
        Arc::clone(spy) as Arc<dyn Runner>,
        platform,
    );
    p.focused = true;
    p
}

fn env_with(snap: Snapshot) -> (TempDir, App, Arc<Spy>) {
    let (t, mut app, _f) = fixture_trash();
    let spy = Arc::new(Spy::default());
    app.ports = Some(pane(snap, &spy, crate::ports::Platform::Linux));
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
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(1000) };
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
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn alt_m_opens_and_closes_the_pane_and_it_has_the_keys() {
    let (_t, mut app, _f) = fixture_trash();
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    let p = app.ports.as_ref().expect("opened");
    assert!(p.focused);
    assert!(app.du.is_none() && app.follow.is_none());
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.ports.is_none(), "the key again closes it");
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    press(&mut app, KeyCode::Esc);
    assert!(app.ports.is_none() && app.running, "Esc closes it");
    // Alt+M from the file panel closes it too
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    press(&mut app, KeyCode::Tab);
    assert!(!app.ports.as_ref().unwrap().focused);
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.ports.is_none());
}

#[test]
fn it_excludes_the_disk_usage_and_follow_panes_both_ways() {
    let (_t, mut app, _f) = fixture_trash();
    press_mods(&mut app, KeyCode::Char('b'), ALT);
    assert!(app.du.is_some());
    // the du pane has the keys: the panel's key needs the focus there first
    press(&mut app, KeyCode::Tab);
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.ports.is_some() && app.du.is_none());
    // the pane has the keys: close it, then the du key from the panel
    press(&mut app, KeyCode::Tab);
    press_mods(&mut app, KeyCode::Char('b'), ALT);
    assert!(app.du.is_some() && app.ports.is_none());
    press(&mut app, KeyCode::Tab);
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.du.is_none());
    // a follow pane goes when the ports open, and the ports when one opens
    let (tx, rx) = std::sync::mpsc::channel();
    drop(tx);
    press(&mut app, KeyCode::Esc);
    app.follow = Some(FollowPane::with_follower(
        app.panels[0].cwd.join("f.txt"),
        Follower::detached(rx),
    ));
    press_mods(&mut app, KeyCode::Char('m'), ALT);
    assert!(app.ports.is_some() && app.follow.is_none());
}

#[test]
fn the_rows_show_in_the_other_panels_place_beside_the_file_panel() {
    let (_t, mut app, _spy) = env_with(snap());
    let right = cols(&mut app, 100, 20, 50, 100);
    let left = cols(&mut app, 100, 20, 0, 50);
    assert!(
        right.contains(crate::i18n::t("열린 포트", "Listening ports")),
        "{right}"
    );
    assert!(
        right.contains("sshd") && right.contains("8080") && right.contains("Node"),
        "{right}"
    );
    assert!(right.contains("tcp"), "{right}");
    assert!(left.contains("adir") && left.contains("SubDir"), "{left}");
}

#[test]
fn full_screen_comes_with_the_view_key_and_a_narrow_window() {
    let (_t, mut app, _spy) = env_with(snap());
    press(&mut app, KeyCode::F(3));
    assert!(app.ports.as_ref().unwrap().full);
    let all = cols(&mut app, 100, 20, 0, 100);
    assert!(all.contains("sshd") && !all.contains("SubDir"), "{all}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.ports.as_ref().unwrap().full && app.ports.is_some());
    // too narrow for two halves
    let narrow = cols(&mut app, 50, 20, 0, 50);
    assert!(narrow.contains("sshd"), "{narrow}");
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
    assert!(app.ports.is_some());
    assert!(!app.ports.as_ref().unwrap().busy(), "no worker was started");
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
    app.ports = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    app.tick();
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no move", |a| {
        crate::platform::same_dir(&a.panels[a.active].cwd, &dir)
    });
    assert!(
        !app.ports.as_ref().unwrap().focused,
        "the keys are the panel's again"
    );
    assert!(app.ports.is_some(), "the pane stays");
}

#[test]
fn a_working_folder_that_cannot_be_read_is_said_in_the_status_line() {
    let (_t, mut app, spy) = env_with(snap());
    app.ports = Some(pane(snap(), &spy, crate::ports::Platform::Windows));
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
    let (_t, mut app) = configured("[keys.bind]\nports = [\"Ctrl+G\"]\n", Some("truecolor"));
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.ports.is_some());
    assert_eq!(
        crate::palette::offer(Action::Ports),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::Ports));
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
    app.ports = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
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
    app.ports = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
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
    app.ports = Some(pane(snap(), &spy, crate::ports::Platform::Mac));
    app.tick();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    let here = app.panels[0].cwd.clone();
    app.ports.as_mut().unwrap().focused = true;
    press(&mut app, KeyCode::Enter);
    wait_status(&mut app, "no message", |a| a.status.is_some());
    assert!(app.trash_views[0].is_some(), "the trash view stays");
    assert!(crate::platform::same_dir(&app.panels[0].cwd, &here));
}
