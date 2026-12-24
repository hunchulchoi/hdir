//! The packages window in the app (HDIR-340): the ways in, the panel's host,
//! the copy and the menu. No package manager is run: a test build starts with
//! one that reaches nothing, and these tests put fakes in its place.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::packages_run::fake::Fake as FakeBrew;
use crate::testutil::FakeStreamCmd;

fn wait_for(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn read(app: &mut App) {
    wait_for(app, "the list", |a| {
        a.packages.as_ref().is_some_and(|p| !p.loading())
    });
}

fn env() -> (Arc<FakeBrew>, TempDir, App) {
    let fake = FakeBrew::brew(&[("wget", "1.0"), ("zsh", "5.9")], &[("zsh", "6.0")]);
    let (t, mut app, _f) = fixture_trash();
    app.packages_local = Some(fake.clone());
    (fake, t, app)
}

fn open() -> (Arc<FakeBrew>, TempDir, App) {
    let (fake, t, mut app) = env();
    app.panel_action(Action::Packages);
    read(&mut app);
    (fake, t, app)
}

fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn packages_a_test_build_reaches_no_package_manager() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _f) = fixture_trash();
        assert!(app.packages_local.is_some(), "never the real one in a test");
        app.panel_action(Action::Packages);
        read(&mut app);
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("패키지 관리자를 찾을 수 없음"), "{text}");
    });
}

#[test]
fn packages_open_from_the_menu_the_palette_and_a_bound_key() {
    let (_fake, _t, mut app) = env();
    keys(&mut app, "\\xa");
    read(&mut app);
    assert_eq!(app.packages.as_ref().unwrap().shown().len(), 2);
    app.panel_action(Action::Packages);
    assert!(app.packages.is_none());
    assert_eq!(
        crate::palette::offer(Action::Packages),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::Packages));
    assert_eq!(Action::from_name("packages"), Some(Action::Packages));
    let cfg = tempfile::tempdir().unwrap();
    fs::write(
        cfg.path().join("config.toml"),
        "[keys.bind]\npackages = \"Ctrl+F11\"\n",
    )
    .unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(app.settings.warnings, Vec::<String>::new());
    app.handle_key(KeyEvent::new(KeyCode::F(11), KeyModifiers::CONTROL));
    assert!(app.packages.is_some());
    // the same key closes it
    app.handle_key(KeyEvent::new(KeyCode::F(11), KeyModifiers::CONTROL));
    assert!(app.packages.is_none());
}

#[test]
fn packages_one_tool_window_at_a_time() {
    let (_fake, _t, mut app) = open();
    app.panel_action(Action::Monitor);
    assert!(app.monitor.is_some() && app.packages.is_none());
    app.panel_action(Action::Packages);
    assert!(app.monitor.is_none() && app.packages.is_some());
    for other in [
        Action::Docker,
        Action::Services,
        Action::Cron,
        Action::Git,
        Action::DiskUsage,
        Action::FailureLog,
    ] {
        app.panel_action(Action::Packages);
        if app.packages.is_none() {
            app.panel_action(Action::Packages);
        }
        app.panel_action(other);
        assert!(app.packages.is_none(), "{other:?}");
    }
}

#[test]
fn packages_the_menu_over_the_window_runs_its_letters() {
    let (fake, _t, mut app) = open();
    let asked = fake.asked();
    keys(&mut app, "\\r");
    read(&mut app);
    assert!(fake.asked() > asked, "read again");
    keys(&mut app, "\\/");
    assert!(app.packages.as_ref().unwrap().typing());
    keys(&mut app, "\\");
    assert_eq!(app.packages.as_ref().unwrap().filter(), "\\");
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "\\l");
    assert!(app.packages.as_ref().unwrap().details());
    keys(&mut app, "\\x");
    assert!(app.packages.is_none());
}

#[test]
fn packages_y_copies_the_name_and_says_so() {
    with_lang(Lang::En, || {
        let (_fake, _t, mut app) = open();
        app.clip_env = crate::clipboard::ClipEnv {
            ssh: true,
            tmux: false,
            os: None,
        };
        keys(&mut app, "y");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains("zsh"), "{said}");
        assert!(!app.osc_out.is_empty());
    });
}

#[test]
fn packages_on_a_server_panel_are_that_servers_over_its_session() {
    let (fake, _t, mut app) = env();
    let streams = FakeStreamCmd::new();
    let child = streams.child();
    app.panels[0].location = Location::Remote(streams.session());
    app.panel_action(Action::Packages);
    child.stderr(b"ssh: connection reset\n");
    child.end(Some(255));
    read(&mut app);
    let pane = app.packages.as_ref().unwrap();
    assert_eq!(pane.host(), Some("prod"));
    assert!(
        pane.error().is_some_and(|e| e.contains("connection reset")),
        "{:?}",
        pane.error()
    );
    assert!(streams.remote_cmds()[0].contains("command -v"));
    assert_eq!(fake.asked(), 0, "nothing on this computer");
}

#[test]
fn packages_a_dead_server_session_does_not_open_the_window() {
    let (fake, _t, mut app) = env();
    let session = FakeStreamCmd::new().session();
    session.set_alive(false);
    app.panels[0].location = Location::Remote(session);
    app.panel_action(Action::Packages);
    assert!(app.packages.is_none());
    assert!(app.status.is_some());
    assert_eq!(fake.asked(), 0);
}

#[test]
fn packages_korean_letters_are_no_keys_but_are_text_in_the_filter() {
    let (_fake, _t, mut app) = open();
    press(&mut app, KeyCode::Char('ㅊ'));
    assert!(app.hangul_notice.is_some());
    let (_fake, _t, mut app) = open();
    keys(&mut app, "/ㅊ");
    assert_eq!(app.packages.as_ref().unwrap().filter(), "ㅊ");
}

/// As the services window: the list of found files is this computer.
#[test]
fn packages_over_a_found_files_list_are_this_computers() {
    let (fake, t, _app) = env();
    fs::write(t.path().join("needle.txt"), "x").unwrap();
    let dst = tempfile::tempdir().unwrap();
    let mut app = App::new(t.path().to_path_buf(), dst.path().to_path_buf());
    app.packages_local = Some(fake.clone());
    settle(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::F(7), KeyModifiers::ALT));
    keys(&mut app, "needle*");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the search", |a| {
        a.search.as_ref().is_some_and(|s| !s.running())
    });
    press(&mut app, KeyCode::Tab);
    settle(&mut app);
    assert!(app.panels[0].is_list());
    app.panel_action(Action::Packages);
    read(&mut app);
    let pane = app.packages.as_ref().unwrap();
    assert_eq!((pane.host(), pane.shown().len()), (None, 2));
    assert!(fake.asked() > 0);
    press(&mut app, KeyCode::Esc);
    assert!(app.panels[0].is_list(), "the list is still there");
}

#[test]
fn packages_in_an_archive_are_this_computers() {
    let (fake, t, _app) = env();
    let dir = t.path().join("arch");
    fs::create_dir(&dir).unwrap();
    super::archive_app::make_zip(&dir.join("a.zip"));
    let mut app = App::new(dir.clone(), dir);
    app.packages_local = Some(fake.clone());
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.active_panel().location.is_archive());
    app.panel_action(Action::Packages);
    read(&mut app);
    let pane = app.packages.as_ref().unwrap();
    assert_eq!((pane.host(), pane.shown().len()), (None, 2));
}

/// The list of a server, then the server is lost.
#[test]
fn packages_a_server_s_list_arrives_and_a_lost_session_says_what_helps() {
    with_lang(Lang::Ko, || {
        let (fake, _t, mut app) = env();
        let streams = FakeStreamCmd::new();
        let list = crate::packages_run::fake::formulae(&[("nginx", "1.27"), ("jq", "1.7")]);
        let newer = crate::packages_run::fake::newer(&[("jq", "1.8")]);
        // the managers, the list, the newer versions, brew's folder
        for answer in ["brew\nLinux\n", &list, &newer, ""] {
            let child = streams.child();
            child.stdout(answer.as_bytes());
            child.stderr(b"\nhdir-end\n");
            child.end(Some(0));
        }
        let session = streams.session();
        app.panels[0].location = Location::Remote(Arc::clone(&session));
        app.panel_action(Action::Packages);
        read(&mut app);
        let pane = app.packages.as_ref().unwrap();
        assert_eq!(pane.error(), None);
        let names: Vec<_> = pane.shown().iter().map(|p| p.name.clone()).collect();
        assert_eq!(names, ["jq", "nginx"]);
        let text = draw_text(&mut app, 120, 30);
        for part in ["prod", "1.8", "업데이트 1개"] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        session.set_alive(false);
        keys(&mut app, "r");
        read(&mut app);
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("SSH 연결이 끊김"), "{text}");
        assert!(text.contains("패널에서"), "{text}");
        assert!(!text.contains("Enter로 재연결"), "{text}");
        assert!(!text.contains("r 다시 시도"), "{text}");
        assert_eq!(fake.asked(), 0);
    });
}

#[cfg(unix)]
#[test]
fn packages_quitting_stops_a_reader_still_at_work() {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let brew = bin.path().join("brew");
    fs::write(
        &brew,
        "#!/bin/sh\nd=$(dirname \"$0\"); echo $$ > \"$d/part\"; mv \"$d/part\" \"$d/pid\"\n\
         exec sleep 30\n",
    )
    .unwrap();
    fs::set_permissions(&brew, fs::Permissions::from_mode(0o755)).unwrap();
    // the window open at the quit, and one closed just before it
    for close_first in [false, true] {
        let (_fake, _t, mut app) = env();
        let dirs = vec![bin.path().to_path_buf()];
        app.packages_local = Some(Arc::new(crate::packages_run::LocalRunner::with_dirs(dirs)));
        let pid = bin.path().join("pid");
        let _ = fs::remove_file(&pid);
        app.panel_action(Action::Packages);
        wait_for(&mut app, "brew runs", |_| pid.exists());
        let pid: i32 = fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
        if close_first {
            app.panel_action(Action::Packages);
        }
        app.terminate();
        app.quit_jobs(Duration::from_millis(50), &mut Vec::new());
        // SAFETY: signal 0 only asks whether the process is there
        let there = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!there, "brew outlives hdir (closed first: {close_first})");
    }
}

// ---- changing (HDIR-340, 2c): every command goes to a fake shell ----

use crate::launcher::Launcher;
use crate::packages_run::fake::out;
use crate::packages_view::PackagesPane;

/// The terminal: what was run, and where. Nothing is.
#[derive(Default)]
struct Shell {
    log: std::sync::Mutex<Vec<String>>,
    cwd: std::sync::Mutex<Vec<PathBuf>>,
    code: std::sync::Mutex<i32>,
}

impl Shell {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Launcher for Shell {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("a change uses run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("a change owns the terminal")
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("key".into());
    }
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        let words: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        self.log.lock().unwrap().push(words.join(" "));
        self.cwd.lock().unwrap().push(cwd.to_path_buf());
        Ok(*self.code.lock().unwrap())
    }
}

thread_local! {
    static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(1_000_000) };
    static BASE: Instant = Instant::now();
}

fn mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(MS.with(std::cell::Cell::get))
}

/// Past the settle time of a question.
fn later() {
    MS.with(|c| c.set(c.get() + 2000));
}

const FAKE: &str = "/nonexistent-hdir-test/brew";

/// The window open over a brew with `zsh` to upgrade and `wget`, a fake
/// terminal, and a screen of 80x24.
fn changing_with(fake: Arc<FakeBrew>) -> (Arc<FakeBrew>, Arc<Shell>, TempDir, App) {
    let (_, t, mut app) = env();
    app.packages_local = Some(fake.clone());
    let shell = Arc::new(Shell::default());
    app.launcher = shell.clone();
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    app.palette_settle = Duration::ZERO;
    app.home_dir = Some(t.path().join("home"));
    app.panel_action(Action::Packages);
    read(&mut app);
    draw_text(&mut app, 80, 24);
    (fake, shell, t, app)
}

fn changing() -> (Arc<FakeBrew>, Arc<Shell>, TempDir, App) {
    changing_with(FakeBrew::brew(
        &[("wget", "1.0"), ("zsh", "5.9")],
        &[("zsh", "6.0")],
    ))
}

fn asking(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::Packages(_))))
}

/// Press `key` and wait for the question.
fn ask(app: &mut App, key: char) {
    press(app, KeyCode::Char(key));
    wait_for(app, "the question", asking);
}

/// Wait until the check has been answered without a question.
fn told(app: &mut App, key: char) -> String {
    press(app, KeyCode::Char(key));
    wait_for(app, "the check", |a| {
        a.packages.as_ref().is_some_and(|p| !p.checking())
    });
    assert!(!asking(app));
    draw_text(app, 80, 24)
}

fn run(app: &mut App) {
    if app.has_pending_run() {
        app.run_pending(|f| Ok(f()));
    }
}

/// Choose the yes button and take it, after a pause.
fn yes(app: &mut App) {
    later();
    if matches!(app.dialog, Some((Dialog::Choice { selected: 1, .. }, _))) {
        press(app, KeyCode::Left);
        later();
    }
    press(app, KeyCode::Enter);
}

#[test]
fn packages_no_change_starts_without_the_answer() {
    with_lang(Lang::Ko, || {
        for key in ['u', 'U', 'd', 'R'] {
            let (_f, shell, _t, mut app) = changing();
            ask(&mut app, key);
            assert!(!app.has_pending_run(), "{key}");
            for _ in 0..5 {
                app.tick();
                run(&mut app);
            }
            assert_eq!(shell.log(), Vec::<String>::new(), "{key}");
            later();
            press(&mut app, KeyCode::Esc);
            assert!(app.dialog.is_none() && !app.has_pending_run(), "{key}");
            app.run_pending(|f| Ok(f()));
            assert_eq!(shell.log(), Vec::<String>::new(), "{key}");
        }
    });
}

#[test]
fn packages_u_asks_with_the_command_and_yes_runs_it_on_the_terminal() {
    with_lang(Lang::Ko, || {
        let (fake, shell, t, mut app) = changing();
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.packages.as_ref().unwrap().selected_count(), 1);
        ask(&mut app, 'u');
        let text = draw_text(&mut app, 80, 24);
        for part in [
            "패키지 업그레이드",
            "이 컴퓨터에서 실행",
            "$ brew upgrade --formula -- zsh",
            "미리 확인하지 않음",
            "[ 업그레이드 ]",
            "[ 취소 ]",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        let asked = fake.asked();
        yes(&mut app);
        assert!(app.has_pending_run());
        run(&mut app);
        assert_eq!(
            shell.log(),
            [format!("{FAKE} upgrade --formula -- zsh"), "key".into()]
        );
        assert_eq!(*shell.cwd.lock().unwrap(), [t.path().join("home")]);
        read(&mut app);
        assert!(fake.asked() > asked, "read again");
        assert_eq!(app.packages.as_ref().unwrap().selected_count(), 0);
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("종료 코드 0"), "{text}");
        assert!(!app.has_pending_run());
    });
}

#[test]
fn packages_all_and_refresh_run_the_managers_own_commands() {
    for (key, want) in [('U', "upgrade"), ('R', "update")] {
        let (_f, shell, _t, mut app) = changing();
        ask(&mut app, key);
        yes(&mut app);
        run(&mut app);
        assert_eq!(shell.log()[0], format!("{FAKE} {want}"));
    }
}

#[test]
fn packages_remove_is_red_and_enter_alone_cancels() {
    let (_f, shell, _t, mut app) = changing();
    ask(&mut app, 'd');
    assert!(matches!(
        app.dialog,
        Some((
            Dialog::Choice {
                danger: true,
                selected: 1,
                ..
            },
            _
        ))
    ));
    later();
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && !app.has_pending_run());

    ask(&mut app, 'd');
    yes(&mut app);
    run(&mut app);
    assert_eq!(shell.log()[0], format!("{FAKE} uninstall --formula -- zsh"));
}

#[test]
fn packages_a_dry_run_that_tells_nothing_is_said_to_be_unknown() {
    with_lang(Lang::Ko, || {
        // the fake answers the dry run with something that is no list
        let (_f, _s, _t, mut app) = changing();
        ask(&mut app, 'd');
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("알 수 없음"), "{text}");
        assert!(!text.contains("지워지는 것 없음"), "{text}");
    });
}

#[test]
fn packages_a_held_or_quick_enter_does_not_answer_the_new_question() {
    for key in ['u', 'U', 'd', 'R'] {
        let (_f, shell, _t, mut app) = changing();
        ask(&mut app, key);
        // the dialog's own guard (the palette's is off here): a choice made
        // at once is not taken by an Enter that comes with it
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Enter);
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        assert!(asking(&app) && !app.has_pending_run(), "{key}");
        run(&mut app);
        assert!(shell.log().is_empty());
    }
}

#[test]
fn packages_enter_alone_cancels_every_change() {
    for key in ['u', 'U', 'd', 'R'] {
        let (_f, shell, _t, mut app) = changing();
        ask(&mut app, key);
        let red = matches!(app.dialog, Some((Dialog::Choice { danger: true, .. }, _)));
        assert_eq!(red, key == 'd', "{key}");
        later();
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none() && !app.has_pending_run(), "{key}");
        run(&mut app);
        assert!(shell.log().is_empty());
    }
}

#[test]
fn packages_y_is_the_only_letter_that_chooses_yes() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for key in ['u', 'U', 'd', 'R'] {
                let (_f, _s, _t, mut app) = changing();
                ask(&mut app, key);
                for c in ['u', 'U', 'd', 'R', 'r'] {
                    later();
                    press(&mut app, KeyCode::Char(c));
                    assert!(asking(&app) && !app.has_pending_run(), "{key} {c}");
                }
                // and Y only chooses: Enter answers
                later();
                press(&mut app, KeyCode::Char('y'));
                assert!(asking(&app) && !app.has_pending_run(), "{key}");
                later();
                press(&mut app, KeyCode::Enter);
                assert!(app.has_pending_run(), "{key}");
            }
        });
    }
}

#[test]
fn packages_the_question_waits_for_the_filter_to_be_closed() {
    let (fake, shell, _t, mut app) = changing();
    fake.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('/'));
    fake.hold.store(false, std::sync::atomic::Ordering::SeqCst);
    wait_for(&mut app, "the check", |a| {
        a.packages.as_ref().is_some_and(|p| !p.checking())
    });
    for _ in 0..5 {
        app.tick();
    }
    assert!(app.dialog.is_none());
    // the Enter that closes the filter, and nothing after it, answers
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the question", asking);
    press(&mut app, KeyCode::Enter);
    assert!(!app.has_pending_run());
    assert!(shell.log().is_empty());
}

#[test]
fn packages_typed_input_is_thrown_away_before_each_command() {
    let (_f, shell, _t, mut app) = changing_with(two_kinds());
    let log = Arc::clone(&shell);
    app.discard_input = Arc::new(move || log.log.lock().unwrap().push("discard".into()));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    ask(&mut app, 'u');
    yes(&mut app);
    run(&mut app);
    assert_eq!(
        shell.log(),
        [
            "discard".to_string(),
            format!("{FAKE} upgrade --formula -- jq"),
            "discard".into(),
            format!("{FAKE} upgrade --cask -- zed"),
            "key".into()
        ]
    );
}

#[test]
fn packages_nothing_is_asked_while_the_list_is_read() {
    with_lang(Lang::Ko, || {
        for key in ['u', 'U', 'd', 'R'] {
            let (fake, _s, _t, mut app) = changing();
            fake.hold.store(true, std::sync::atomic::Ordering::SeqCst);
            press(&mut app, KeyCode::Char('r'));
            press(&mut app, KeyCode::Char(key));
            assert!(!app.packages.as_ref().unwrap().checking(), "{key}");
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("목록을 읽는 중"), "{key}\n{text}");
            fake.hold.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    });
}

#[test]
fn packages_a_waiting_question_goes_when_the_list_is_read_again() {
    let (_f, _s, _t, mut app) = changing();
    press(&mut app, KeyCode::Char('d'));
    // a menu over the window keeps the question waiting
    press(&mut app, KeyCode::Char('\\'));
    wait_for(&mut app, "the check", |a| {
        a.packages.as_ref().is_some_and(PackagesPane::has_ask)
    });
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::Char('r'));
    read(&mut app);
    for _ in 0..5 {
        app.tick();
    }
    assert!(app.dialog.is_none());
    assert!(!app.packages.as_ref().unwrap().has_ask());
}

/// The answer yes to `u`, then `run_pending` with this terminal; what the
/// window says after it.
fn after(
    fake: Arc<FakeBrew>,
    code: i32,
    suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
) -> String {
    let (_f, shell, _t, mut app) = changing_with(fake);
    *shell.code.lock().unwrap() = code;
    ask(&mut app, 'u');
    yes(&mut app);
    app.run_pending(suspend);
    read(&mut app);
    draw_text(&mut app, 120, 30)
}

fn one() -> Arc<FakeBrew> {
    FakeBrew::brew(&[("jq", "1")], &[("jq", "2")])
}

fn on_web() -> Arc<FakeBrew> {
    let mut fake = one();
    Arc::get_mut(&mut fake).unwrap().host = Some("web".into());
    fake
}

#[test]
fn packages_a_command_stopped_by_a_signal_or_a_lost_server_is_said_so() {
    with_lang(Lang::Ko, || {
        for code in [-1, 130] {
            let text = after(one(), code, |f| Ok(f()));
            assert!(text.contains("중단됨"), "{code}\n{text}");
            assert!(!text.contains("종료 코드 -1"), "{text}");
        }
        let text = after(on_web(), 255, |f| Ok(f()));
        assert!(text.contains("연결이 끊겼을 수 있"), "{text}");
        assert!(text.contains("일부만 실행"), "{text}");
        // 255 of a command here is a plain status
        let text = after(one(), 255, |f| Ok(f()));
        assert!(text.contains("종료 코드 255"), "{text}");
        assert!(!text.contains("연결"), "{text}");
    });
}

#[test]
fn packages_a_failed_terminal_restore_says_whether_the_commands_ran() {
    with_lang(Lang::Ko, || {
        let gone = || std::io::Error::other("tty gone");
        let text = after(one(), 0, |_| Err(gone()));
        assert!(text.contains("tty gone"), "{text}");
        assert!(text.contains("실행하지 않"), "{text}");
        let text = after(one(), 0, |f| {
            let _ = f();
            Err(gone())
        });
        assert!(text.contains("tty gone"), "{text}");
        assert!(text.contains("명령은 실행됨"), "{text}");
        assert!(text.contains("종료 코드 0"), "{text}");
    });
}

fn two_kinds() -> Arc<FakeBrew> {
    let fake = FakeBrew::brew(&[], &[]);
    let installed = serde_json::json!({
        "formulae": [{"name": "jq", "full_name": "jq", "linked_keg": "1"}],
        "casks": [{"token": "zed", "full_token": "zed", "installed": "1"}],
    });
    *fake.installed.lock().unwrap() = out(0, &installed.to_string(), "");
    let newer = serde_json::json!({
        "formulae": [{"name": "jq", "current_version": "2"}],
        "casks": [{"name": "zed", "current_version": "2"}],
    });
    *fake.outdated.lock().unwrap() = out(0, &newer.to_string(), "");
    fake
}

#[test]
fn packages_the_box_without_a_terminal_copies_the_whole_commands_with_y() {
    with_lang(Lang::Ko, || {
        let (_f, shell, _t, mut app) = changing_with(two_kinds());
        app.clip_env = crate::clipboard::ClipEnv {
            ssh: true,
            tmux: false,
            os: None,
        };
        app.log_in_without_a_terminal();
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('u'));
        wait_for(&mut app, "the box", |a| a.dialog.is_some());
        let text = draw_text(&mut app, 40, 12);
        assert!(text.contains("(y)"), "{text}");
        later();
        press(&mut app, KeyCode::Char('y'));
        assert!(app.dialog.is_none() && !app.has_pending_run());
        let want = "brew upgrade --formula -- jq\nbrew upgrade --cask -- zed";
        let want = crate::clipboard::emit(want.as_bytes(), crate::clipboard::Wrap::Plain).unwrap();
        assert_eq!(app.osc_out.back(), Some(&want));
        assert!(shell.log().is_empty());
    });
}

#[test]
fn packages_a_hangul_key_does_not_answer_the_question() {
    let (_f, _s, _t, mut app) = changing();
    ask(&mut app, 'u');
    later();
    press(&mut app, KeyCode::Char('ㅛ'));
    assert!(app.hangul_notice.is_some() && asking(&app));
    later();
    press(&mut app, KeyCode::Enter);
    assert!(app.hangul_notice.is_none() && asking(&app));
    assert!(!app.has_pending_run());
}

#[test]
fn packages_esc_cancels_a_check_under_way() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = changing();
        fake.hold.store(true, std::sync::atomic::Ordering::SeqCst);
        press(&mut app, KeyCode::Char('d'));
        assert!(app.packages.as_ref().unwrap().checking());
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("확인 중"), "{text}");
        press(&mut app, KeyCode::Esc);
        assert!(!app.packages.as_ref().unwrap().checking());
        wait_for(&mut app, "the dry run stops", |_| {
            fake.stopped.load(std::sync::atomic::Ordering::SeqCst) == 1
        });
        app.tick();
        assert!(app.dialog.is_none() && app.packages.is_some());
    });
}

#[test]
fn packages_a_question_goes_with_its_window_and_manager() {
    let (_f, shell, _t, mut app) = changing();
    ask(&mut app, 'u');
    app.packages = None;
    app.tick();
    assert!(app.dialog.is_none());

    // answered before a tick has seen that the window is another one
    app.panel_action(Action::Packages);
    read(&mut app);
    ask(&mut app, 'u');
    app.panel_action(Action::Packages);
    app.panel_action(Action::Packages);
    assert!(app.packages.is_none() || !app.has_pending_run());
    yes(&mut app);
    assert!(!app.has_pending_run());
    run(&mut app);
    assert!(shell.log().is_empty());
}

#[test]
fn packages_the_first_command_that_fails_ends_it_and_the_rest_is_named() {
    with_lang(Lang::Ko, || {
        let (_f, shell, _t, mut app) = changing_with(two_kinds());
        *shell.code.lock().unwrap() = 1;
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        ask(&mut app, 'u');
        yes(&mut app);
        run(&mut app);
        assert_eq!(
            shell.log(),
            [format!("{FAKE} upgrade --formula -- jq"), "key".into()]
        );
        read(&mut app);
        let text = draw_text(&mut app, 100, 30);
        assert!(text.contains("종료 코드 1"), "{text}");
        assert!(
            text.contains("실행하지 않음: $ brew upgrade --cask -- zed"),
            "{text}"
        );
    });
}

#[test]
fn packages_hdir_is_not_removed_and_its_upgrade_is_the_update_function() {
    with_lang(Lang::Ko, || {
        let ours = "hunchulchoi/tap/hdir";
        let fake = FakeBrew::brew(&[(ours, "0.1.0")], &[(ours, "0.2.0")]);
        let (_f, shell, _t, mut app) = changing_with(fake);
        let text = told(&mut app, 'd');
        assert!(text.contains("지우지 않음"), "{text}");
        let text = told(&mut app, 'u');
        assert!(text.contains("업데이트 기능"), "{text}");
        assert!(shell.log().is_empty());
    });
}

#[test]
fn packages_a_server_question_names_it() {
    with_lang(Lang::Ko, || {
        let mut fake = FakeBrew::brew(&[("jq", "1")], &[("jq", "2")]);
        Arc::get_mut(&mut fake).unwrap().host = Some("web".into());
        let (_f, _s, _t, mut app) = changing_with(fake);
        ask(&mut app, 'u');
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("서버 web에서 실행"), "{text}");
    });
}

#[test]
fn packages_on_a_server_the_command_goes_over_ssh_on_the_terminal() {
    let (fake, _t, mut app) = env();
    let shell = Arc::new(Shell::default());
    app.launcher = shell.clone();
    app.mono = mono;
    app.palette_settle = Duration::ZERO;
    let streams = FakeStreamCmd::new();
    let list = crate::packages_run::fake::formulae(&[("jq", "1.7")]);
    let newer = crate::packages_run::fake::newer(&[]);
    for answer in ["brew\nLinux\n", &list, &newer, ""] {
        let child = streams.child();
        child.stdout(answer.as_bytes());
        child.stderr(b"\nhdir-end\n");
        child.end(Some(0));
    }
    app.panels[0].location = Location::Remote(streams.session());
    app.panel_action(Action::Packages);
    read(&mut app);
    draw_text(&mut app, 80, 24);
    ask(&mut app, 'R');
    yes(&mut app);
    run(&mut app);
    let line = shell.log()[0].clone();
    assert!(line.starts_with("ssh "), "{line}");
    assert!(line.contains(" -t ") && line.contains("update"), "{line}");
    assert_eq!(fake.asked(), 0);
}

#[test]
fn packages_the_window_without_a_terminal_only_shows_the_command() {
    with_lang(Lang::Ko, || {
        let (_f, shell, _t, mut app) = changing();
        app.log_in_without_a_terminal();
        press(&mut app, KeyCode::Char('u'));
        wait_for(&mut app, "the notice", |a| a.dialog.is_some());
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("$ brew upgrade --formula -- zsh"), "{text}");
        assert!(text.contains("터미널에서 실행하세요"), "{text}");
        later();
        press(&mut app, KeyCode::Enter);
        assert!(!app.has_pending_run());
        assert!(shell.log().is_empty());
    });
}

fn busy(app: &mut App) -> std::sync::mpsc::Sender<BgResult> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Undo,
    });
    tx
}

#[test]
fn packages_a_running_job_refuses_at_the_question_the_answer_and_the_run() {
    // at the question
    let (_f, shell, _t, mut app) = changing();
    let tx = busy(&mut app);
    press(&mut app, KeyCode::Char('u'));
    wait_for(&mut app, "the refusal", |a| a.quit_block.is_open());
    assert!(!asking(&app) && !app.has_pending_run());
    drop(tx);

    // at the answer, and between the answer and the run
    for after_yes in [false, true] {
        let (_f, _s, _t, mut app) = changing_with(one());
        ask(&mut app, 'u');
        let tx = (!after_yes).then(|| busy(&mut app));
        yes(&mut app);
        let tx = tx.unwrap_or_else(|| busy(&mut app));
        app.run_pending(|f| Ok(f()));
        assert!(app.quit_block.is_open() && !app.has_pending_run());
        drop(tx);
    }
    assert!(shell.log().is_empty());
}

#[test]
fn packages_a_front_end_without_a_terminal_drops_the_queued_change() {
    let (_f, shell, _t, mut app) = changing();
    ask(&mut app, 'u');
    yes(&mut app);
    assert!(app.cancel_pending_actions("no terminal"));
    run(&mut app);
    assert!(shell.log().is_empty());
}

#[test]
fn packages_a_small_screen_keeps_the_buttons_and_counts_what_does_not_fit() {
    with_lang(Lang::Ko, || {
        let names: Vec<String> = (0..60).map(|i| format!("package-number-{i:02}")).collect();
        let all: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "1")).collect();
        for key in ['u', 'd'] {
            let newer: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "2")).collect();
            let (_f, _s, _t, mut app) = changing_with(FakeBrew::brew(&all, &newer));
            for _ in 0..names.len() {
                press(&mut app, KeyCode::Char(' '));
            }
            draw_text(&mut app, 50, 14);
            ask(&mut app, key);
            for (w, h) in [(50, 14), (120, 40), (44, 12)] {
                draw_text(&mut app, w, h);
                app.tick();
                let text = draw_text(&mut app, w, h);
                assert!(text.contains("[ 취소 ]"), "{key} {w}x{h}\n{text}");
                assert!(text.contains("N/Esc"), "{key} {w}x{h}\n{text}");
                assert!(text.contains("brew"), "{key} {w}x{h}\n{text}");
                assert!(text.contains("외 "), "{key} {w}x{h}\n{text}");
            }
            // too small for it: no yes
            draw_text(&mut app, 30, 7);
            app.tick();
            yes(&mut app);
            assert!(!app.has_pending_run(), "{key}");
        }
    });
}

#[test]
fn packages_a_yes_for_another_screen_size_is_not_taken() {
    let (_f, _s, _t, mut app) = changing();
    ask(&mut app, 'u');
    // resized and not yet ticked
    draw_text(&mut app, 40, 12);
    yes(&mut app);
    assert!(asking(&app) && !app.has_pending_run());
}

/// An Enter that was held when the question opened does not even close it.
#[test]
fn packages_an_enter_on_its_way_does_not_close_the_new_question() {
    let (_f, _s, _t, mut app) = changing();
    app.palette_settle = Duration::from_secs(60);
    ask(&mut app, 'u');
    press(&mut app, KeyCode::Enter);
    assert!(asking(&app));
}

#[test]
fn packages_every_question_says_its_keys() {
    with_lang(Lang::Ko, || {
        for key in ['u', 'U', 'd', 'R'] {
            let (_f, _s, _t, mut app) = changing();
            ask(&mut app, key);
            let text = draw_text(&mut app, 100, 24);
            for part in ["←/→/Tab", "Y: ", "Enter: 고른 버튼", "N/Esc: 취소"] {
                assert!(text.contains(part), "{key} {part}\n{text}");
            }
        }
    });
}

#[test]
fn packages_u_on_what_has_no_newer_version_asks_nothing() {
    with_lang(Lang::Ko, || {
        let (_f, shell, _t, mut app) = changing();
        // wget: the list was checked and nothing newer is there
        press(&mut app, KeyCode::Down);
        let text = told(&mut app, 'u');
        assert!(text.contains("새 버전이 없음: wget"), "{text}");
        assert!(shell.log().is_empty());
        // of both chosen, the one with a newer version alone, and it is said
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        ask(&mut app, 'u');
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("-- zsh "), "{text}");
        assert!(text.contains("새 버전이 없어 뺌: wget"), "{text}");
        yes(&mut app);
        run(&mut app);
        assert_eq!(shell.log()[0], format!("{FAKE} upgrade --formula -- zsh"));
    });
}

#[test]
fn packages_u_asks_where_a_newer_version_is_not_known() {
    let fake = FakeBrew::brew(&[("jq", "1")], &[]);
    *fake.outdated.lock().unwrap() = out(1, "", "Error: offline");
    let (_f, _s, _t, mut app) = changing_with(fake);
    ask(&mut app, 'u');
}

#[test]
fn packages_a_success_is_no_warning() {
    with_lang(Lang::Ko, || {
        let (_f, _s, _t, mut app) = changing();
        ask(&mut app, 'u');
        yes(&mut app);
        run(&mut app);
        read(&mut app);
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        let row = (0..24)
            .find(|&y| {
                let line: String = (0..80).map(|x| buf[(x, y)].symbol()).collect();
                line.contains("0)")
            })
            .expect("the success line");
        let line: String = (0..80).map(|x| buf[(x, row)].symbol()).collect();
        assert!(!line.contains('!'), "{line}");
        let x = (0..80).find(|&x| buf[(x, row)].symbol() == "0").unwrap();
        assert_ne!(buf[(x, row)].fg, app.theme.error, "{line}");
    });
}
