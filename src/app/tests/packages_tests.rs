//! The packages window in the app (HDIR-340): the ways in, the panel's host,
//! the copy and the menu. No package manager is run: a test build starts with
//! one that reaches nothing, and these tests put fakes in its place.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::packages::Manager;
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
    // the keys of a test come back to back: that is no paste, except in the
    // tests of a paste, which set the gap
    app.palette_paste_gap = Duration::ZERO;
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
        Action::Settings,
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
            ..Default::default()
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
    let bin = tempfile::tempdir().unwrap();
    let brew = bin.path().join("brew");
    crate::testutil::write_script(
        &brew,
        "#!/bin/sh\nd=$(dirname \"$0\"); echo $$ > \"$d/part\"; mv \"$d/part\" \"$d/pid\"\n\
         exec sleep 30\n",
    );
    // the window open at the quit, and one closed just before it
    for close_first in [false, true] {
        let (_fake, _t, mut app) = env();
        app.reader_stop = super::docker_pane::UNHURRIED;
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
        app.quit_jobs(Duration::from_secs(30), &mut Vec::new());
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
    /// The codes of the first commands, before `code`.
    codes: std::sync::Mutex<std::collections::VecDeque<i32>>,
    /// Ctrl+C is pressed during this command (from 1; 0: never).
    ctrl_c: std::sync::Mutex<usize>,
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
    fn interrupted(&self) -> bool {
        let at = *self.ctrl_c.lock().unwrap();
        at > 0 && self.cwd.lock().unwrap().len() >= at
    }
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        let words: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
        self.log.lock().unwrap().push(words.join(" "));
        self.cwd.lock().unwrap().push(cwd.to_path_buf());
        let next = self.codes.lock().unwrap().pop_front();
        Ok(next.unwrap_or_else(|| *self.code.lock().unwrap()))
    }
}

thread_local! {
    static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(1_000_000) };
    static BASE: Instant = Instant::now();
}

fn mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(MS.with(std::cell::Cell::get))
}

fn after_ms(ms: u64) {
    MS.with(|c| c.set(c.get() + ms));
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
        assert_eq!(app.restart_loses(), None);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.packages.as_ref().unwrap().selected_count(), 1);
        assert_eq!(app.restart_loses(), Some("고른 패키지가 있어"));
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
fn packages_f8_and_delete_ask_as_d_does() {
    let keys: [&[KeyCode]; 5] = [
        &[KeyCode::Char('d')],
        &[KeyCode::F(8)],
        &[KeyCode::Delete],
        &[KeyCode::Char('\\'), KeyCode::Char('d')],
        &[KeyCode::Char('\\'), KeyCode::Char('8')],
    ];
    for way in keys {
        let (_f, shell, _t, mut app) = changing();
        for key in way {
            press(&mut app, *key);
        }
        wait_for(&mut app, "the question", asking);
        // Cancel comes first
        later();
        press(&mut app, KeyCode::Enter);
        assert!(!asking(&app) && !app.has_pending_run(), "{way:?}");
        assert!(shell.log().is_empty(), "{way:?}");
    }
}

/// The first press only ends what is typed.
#[test]
fn packages_f8_and_delete_ask_nothing_while_a_text_is_typed() {
    for (open, key) in [
        ('/', KeyCode::F(8)),
        ('/', KeyCode::Delete),
        ('i', KeyCode::F(8)),
        ('i', KeyCode::Delete),
    ] {
        let (_f, shell, _t, mut app) = changing();
        press(&mut app, KeyCode::Char(open));
        assert!(app.packages.as_ref().unwrap().typing());
        press(&mut app, key);
        let pane = app.packages.as_ref().unwrap();
        assert!(!pane.checking() && !asking(&app), "{open} {key}");
        assert!(shell.log().is_empty(), "{open} {key}");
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

/// winget with three packages to upgrade.
fn winget() -> (Arc<Shell>, TempDir, App) {
    let (_f, shell, t, app) = changing_with(FakeBrew::winget(&[
        &["One", "Made.One", "1", "2"],
        &["Two", "Made.Two", "1", "2"],
        &["Three", "Made.Zed", "1", "2"],
        &["hdir", "hunchulchoi.hdir", "0.1", "0.2"],
    ]));
    (shell, t, app)
}

/// `U` answered yes, the commands ending with `codes`.
fn winget_all(codes: &[i32]) -> (Arc<Shell>, TempDir, App) {
    let (shell, t, mut app) = winget();
    shell.codes.lock().unwrap().extend(codes);
    ask(&mut app, 'U');
    yes(&mut app);
    run(&mut app);
    read(&mut app);
    (shell, t, app)
}

/// The commands that were run, by the id.
fn ids_run(shell: &Shell) -> Vec<String> {
    let log = shell.log();
    let ids = log.iter().filter_map(|l| l.split(" --id ").nth(1));
    ids.map(|l| l.split(' ').next().unwrap().to_string())
        .collect()
}

#[test]
fn packages_winget_goes_on_after_a_failure_and_tells_it_once() {
    with_lang(Lang::Ko, || {
        let (shell, _t, mut app) = winget_all(&[0x8A15_010C_u32 as i32, 7]);
        assert_eq!(ids_run(&shell), ["Made.One", "Made.Zed", "Made.Two"]);
        assert_eq!(shell.log().iter().filter(|l| *l == "key").count(), 1);
        assert!(app.fail_box_visible());
        let text = draw_text(&mut app, 120, 30);
        for part in [
            "완료 1, 실패 2",
            "Made.One: 설치를 취소했습니다. (0x8A15010C)",
            "Made.Zed: 종료 코드 7",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        app.dismiss_failures();
        assert!(!app.fail_box_visible(), "one box, not one for each");
        assert!(draw_text(&mut app, 120, 30).contains("완료 1, 실패 2"));
    });
}

#[test]
fn packages_winget_stops_at_ctrl_c() {
    with_lang(Lang::Ko, || {
        for code in [0x8A15_0005_u32 as i32, 0xC000_013A_u32 as i32, -1] {
            let (shell, _t, mut app) = winget_all(&[0, code]);
            assert_eq!(ids_run(&shell).len(), 2, "{code}");
            let text = draw_text(&mut app, 120, 30);
            assert!(
                text.contains("완료 1, 실패 1, 중단하여 시작하지 않음 1"),
                "{text}"
            );
        }
    });
}

/// The program Ctrl+C stopped may end with any code, or well.
#[test]
fn packages_winget_stops_at_ctrl_c_whatever_the_code() {
    with_lang(Lang::Ko, || {
        for (code, said) in [
            (5, "완료 0, 실패 1, 중단하여 시작하지 않음 2"),
            (0, "완료 1, 실패 0, 중단하여 시작하지 않음 2"),
        ] {
            let (shell, _t, mut app) = winget();
            *shell.ctrl_c.lock().unwrap() = 1;
            shell.codes.lock().unwrap().push_back(code);
            ask(&mut app, 'U');
            yes(&mut app);
            run(&mut app);
            read(&mut app);
            assert_eq!(ids_run(&shell), ["Made.One"], "{code}");
            assert!(!app.fail_box_visible(), "it was wanted");
            let text = draw_text(&mut app, 120, 30);
            // no success either
            assert!(text.contains(&format!("! {said}")), "{text}");
        }
    });
}

#[test]
fn packages_winget_changes_what_is_chosen() {
    for (key, command) in [
        ('u', "winget upgrade --id Made.One --exact --source winget"),
        (
            'd',
            "winget uninstall --id Made.One --exact --source winget",
        ),
        ('R', "winget source update --name winget"),
    ] {
        let (shell, _t, mut app) = winget();
        while app.packages.as_ref().unwrap().current().unwrap().id != "Made.One" {
            press(&mut app, KeyCode::Down);
        }
        ask(&mut app, key);
        // Enter alone is no
        later();
        press(&mut app, KeyCode::Enter);
        assert!(!app.has_pending_run(), "{key}");
        ask(&mut app, key);
        yes(&mut app);
        run(&mut app);
        let want = format!("/nonexistent-hdir-test/{command}");
        assert_eq!(shell.log(), [want, "key".to_string()]);
    }
}

#[test]
fn packages_winget_without_the_terminal_runs_nothing_and_says_so() {
    with_lang(Lang::Ko, || {
        let (shell, _t, mut app) = winget();
        ask(&mut app, 'U');
        yes(&mut app);
        app.run_pending(|_| Err(std::io::Error::other("no tty")));
        read(&mut app);
        assert!(shell.log().is_empty() && !app.fail_box_visible());
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("명령은 실행하지 않음: no tty"), "{text}");
        assert!(!text.contains("완료 0"), "{text}");

        // run, and then the screen does not come back
        ask(&mut app, 'U');
        yes(&mut app);
        app.run_pending(|f| {
            let _ = f();
            Err(std::io::Error::other("gone"))
        });
        read(&mut app);
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("완료 3, 실패 0"), "{text}");
        assert!(text.contains("명령은 실행됨): gone"), "{text}");
    });
}

/// One command for each, below each other in the one box of the window; one
/// that fails does not keep the next from running, closing the box does.
#[test]
fn packages_winget_in_a_window_runs_in_its_box() {
    with_lang(Lang::Ko, || {
        for closes in [false, true] {
            let (shell, _t, mut app) = winget();
            app.log_in_without_a_terminal();
            let starts = super::box_tests::fake_starts(&mut app);
            ask(&mut app, 'U');
            yes(&mut app);
            assert!(app.work_in_a_box());
            for i in 0..3 {
                super::shell_tests::until(&mut app, |_| starts.lock().unwrap().len() > i);
                super::shell_tests::until(&mut app, |a| a.box_takes_text());
                assert!(app.box_is_alone());
                draw_text(&mut app, 120, 30);
                let said = app.box_text();
                assert_eq!(
                    said.matches("$ winget upgrade --id").count(),
                    i + 1,
                    "{said}"
                );
                if closes && i == 1 {
                    app.request_quit();
                    let shown = draw_text(&mut app, 120, 30);
                    assert!(shown.contains("반쯤 된 채"), "{shown}");
                    app.request_quit();
                    break;
                }
                starts.lock().unwrap()[i].1.exits(u32::from(i == 0));
            }
            if !closes {
                super::shell_tests::until(&mut app, |a| a.box_waits_for_a_key());
                draw_text(&mut app, 120, 30);
                let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                app.handle_event(Event::Key(enter));
            }
            super::shell_tests::until(&mut app, |a| !a.box_is_open());
            assert!(app.running && shell.log().is_empty());
            let ran = starts.lock().unwrap().len();
            assert_eq!(ran, if closes { 2 } else { 3 });
            read(&mut app);
            let (boxes, _) = app.fail_box.take();
            let told = format!("{boxes:?}");
            assert!(told.contains("Made.One"), "{told}");
            assert_eq!(told.contains("중단하여 시작하지 않음 1"), closes, "{told}");
        }
    });
}

#[test]
fn packages_winget_that_succeeds_opens_no_box() {
    with_lang(Lang::Ko, || {
        let (shell, _t, mut app) = winget_all(&[]);
        assert_eq!(ids_run(&shell).len(), 3);
        assert!(!app.fail_box_visible());
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("완료 3, 실패 0"), "{text}");
    });
}

/// `I` on the results of a search: what is chosen, one command each.
#[test]
fn packages_winget_installs_what_a_search_found() {
    use crate::packages_winget::tests::made;
    let fake = FakeBrew::winget(&[&["One", "Made.One", "1", "2"]]);
    let table = made(
        &["이름", "장치 ID", "버전", "원본"],
        &[
            &["New A", "Made.NewA", "1", "winget"],
            &["New B", "Made.NewB", "3", "winget"],
        ],
    );
    *fake.found.lock().unwrap() = out(0, &table, "");
    let (_f, shell, _t, mut app) = changing_with(fake);
    search_for(&mut app, "new");
    assert_eq!(found(&app), ["New A", "New B"]);
    let command = |id| format!("winget install --id {id} --exact --source winget --no-upgrade");

    // the one under the cursor; Enter alone is no
    ask(&mut app, 'I');
    let text = draw_text(&mut app, 120, 30);
    assert!(text.contains("winget install"), "{text}");
    assert!(text.contains("Made.NewA") && !text.contains("$ winget upgrade"));
    later();
    press(&mut app, KeyCode::Enter);
    assert!(!app.has_pending_run() && shell.log().is_empty());

    // both, by selection
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(pane(&app).selected_count(), 2);
    ask(&mut app, 'I');
    yes(&mut app);
    run(&mut app);
    let ran = |id| format!("/nonexistent-hdir-test/{}", command(id));
    assert_eq!(
        shell.log(),
        [ran("Made.NewA"), ran("Made.NewB"), "key".to_string()]
    );
}

/// The window is gone before the commands run: the result is not lost, and a
/// window opened since is not told of it.
#[test]
fn packages_winget_tells_the_status_line_when_the_window_is_closed() {
    with_lang(Lang::Ko, || {
        for (codes, said, fails) in [
            (vec![], "완료 3, 실패 0", false),
            (vec![7], "완료 2, 실패 1", true),
        ] {
            for again in [false, true] {
                let (shell, _t, mut app) = winget();
                shell.codes.lock().unwrap().extend(&codes);
                ask(&mut app, 'U');
                yes(&mut app);
                assert!(app.has_pending_run());
                app.packages = None;
                if again {
                    app.panel_action(Action::Packages);
                    read(&mut app);
                }
                run(&mut app);
                assert_eq!(ids_run(&shell).len(), 3, "it was answered yes");
                assert_eq!(app.status.as_deref(), Some(said), "{again}");
                assert_eq!(app.fail_box_visible(), fails, "{again}");
                assert_eq!(app.packages.is_some(), again);
            }
        }
    });
}

/// One entry for the whole run: the counts, and each id with its reason.
#[test]
fn packages_winget_records_a_failed_run_once() {
    with_lang(Lang::Ko, || {
        let kept = |codes: &[i32]| {
            let conf = tempfile::tempdir().unwrap();
            let (shell, _t, mut app) = winget();
            app.configure(Some(conf.path().to_path_buf()), None);
            shell.codes.lock().unwrap().extend(codes);
            ask(&mut app, 'U');
            yes(&mut app);
            run(&mut app);
            read(&mut app);
            assert!(app.flush_failure_log(Duration::from_secs(60)));
            crate::failure_log::read(conf.path())
        };
        let entries = kept(&[0x8A15_010C_u32 as i32, 7]);
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert!(e.title.starts_with("winget 실패: "), "{}", e.title);
        assert_eq!(e.summary, "완료 1, 실패 2");
        assert_eq!(
            e.details,
            [
                "Made.One: 설치를 취소했습니다. (0x8A15010C)",
                "Made.Zed: 종료 코드 7"
            ]
        );
        assert_eq!((&e.note, &e.server), (&None, &None));
        // neither a success nor what the person stopped is a failure
        assert!(kept(&[]).is_empty());
        assert!(kept(&[0, -1]).is_empty());
    });
}

/// The rule for pasted text holds for winget too: its letters start nothing,
/// and a check the first of them started is dropped.
#[test]
fn packages_winget_pasted_keys_change_nothing() {
    use crate::packages_winget::tests::made;
    let table = made(
        &["이름", "장치 ID", "버전", "원본"],
        &[&["New A", "Made.NewA", "1", "winget"]],
    );
    for (paste, search) in [
        ("zu", false),
        ("zU", false),
        ("zd", false),
        ("zR", false),
        ("uz", false),
        ("Uz", false),
        ("dz", false),
        ("Rz", false),
        ("zI", true),
        ("Iz", true),
    ] {
        let fake = FakeBrew::winget(&[&["One", "Made.One", "1", "2"]]);
        *fake.found.lock().unwrap() = out(0, &table, "");
        let (_f, shell, _t, mut app) = changing_with(fake);
        if search {
            search_for(&mut app, "new");
        }
        app.palette_paste_gap = Duration::from_millis(30);
        later();
        for c in paste.chars() {
            press(&mut app, KeyCode::Char(c));
            after_ms(1);
        }
        assert!(!pane(&app).checking() && !pane(&app).has_ask(), "{paste}");
        app.tick();
        assert!(!asking(&app) && !app.has_pending_run(), "{paste}");
        assert!(shell.log().is_empty(), "{paste}");
        // after a pause it is a person's key
        later();
        ask(&mut app, if search { 'I' } else { 'u' });
    }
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
        let x = (40..80).find(|&x| buf[(x, row)].symbol() == "0").unwrap();
        assert_ne!(buf[(x, row)].fg, app.theme.error, "{line}");
    });
}

// ---- searching and installing (HDIR-340, 3) ----

/// `wget` and `zsh` installed; a search finds `ripgrep`, `wget` and the cask
/// `rip-app`.
fn searching() -> (Arc<FakeBrew>, Arc<Shell>, TempDir, App) {
    let (fake, shell, t, app) = changing();
    *fake.found.lock().unwrap() = out(0, "ripgrep\nwget\n", "");
    *fake.casks.lock().unwrap() = out(0, "rip-app\n", "");
    (fake, shell, t, app)
}

fn pane(app: &App) -> &PackagesPane {
    app.packages.as_ref().unwrap()
}

/// The search has been answered.
fn answered(app: &mut App) {
    wait_for(app, "the answer", |a| {
        a.packages.as_ref().is_some_and(|p| !p.searching())
    });
}

fn search_for(app: &mut App, text: &str) {
    press(app, KeyCode::Char('i'));
    keys(app, text);
    press(app, KeyCode::Enter);
    answered(app);
}

fn found(app: &App) -> Vec<String> {
    pane(app).shown().iter().map(|p| p.name.clone()).collect()
}

fn under(app: &App) -> String {
    pane(app)
        .current()
        .map(|p| p.name.clone())
        .unwrap_or_default()
}

fn searches(fake: &FakeBrew) -> Vec<String> {
    let asked = fake.asked.lock().unwrap();
    asked
        .iter()
        .filter(|l| l.contains("search"))
        .cloned()
        .collect()
}

fn line<'a>(text: &'a str, part: &str) -> &'a str {
    text.lines()
        .find(|l| l.contains(part))
        .unwrap_or_else(|| panic!("no {part}\n{text}"))
}

#[test]
fn packages_i_types_a_line_and_only_enter_searches() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        press(&mut app, KeyCode::Char('i'));
        // letters of commands, Hangul and the leader key are text
        keys(&mut app, "u d\\ㅇ한");
        assert!(app.hangul_notice.is_none() && app.leader.is_none());
        app.tick();
        assert!(searches(&fake).is_empty() && !asking(&app));
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("검색: u d\\ㅇ한_"), "{text}");
        for _ in 0..6 {
            press(&mut app, KeyCode::Backspace);
        }
        keys(&mut app, "rip");
        press(&mut app, KeyCode::Enter);
        answered(&mut app);
        assert_eq!(
            searches(&fake),
            ["brew search --formula -- rip", "brew search --cask -- rip"]
        );
    });
}

#[test]
fn packages_a_pasted_text_goes_into_the_search_line() {
    with_lang(Lang::Ko, || {
        let (_f, _s, _t, mut app) = searching();
        press(&mut app, KeyCode::Char('i'));
        app.burst = true;
        keys(&mut app, "d u q");
        app.burst = false;
        assert!(draw_text(&mut app, 80, 24).contains("검색: d u q_"));
        press(&mut app, KeyCode::Esc);
        assert!(app.packages.is_some() && !asking(&app));
        assert_eq!(found(&app), ["zsh", "wget"]);
    });
}

#[test]
fn packages_the_results_say_what_they_are() {
    with_lang(Lang::Ko, || {
        let (_f, _s, _t, mut app) = searching();
        search_for(&mut app, "rip");
        assert_eq!(found(&app), ["rip-app", "ripgrep", "wget"]);
        let text = draw_text(&mut app, 100, 24);
        line(&text, "검색 · brew · 이 컴퓨터 · /rip · 3개 찾음");
        for head in ["이름", "설치됨", "설명", "종류"] {
            line(&text, head);
        }
        assert!(line(&text, "ripgrep").contains("아니오"), "{text}");
        assert!(line(&text, "rip-app").contains("cask"), "{text}");
        // the version of the list
        assert!(line(&text, "wget").contains("1.0"), "{text}");
        assert!(!text.contains("zsh"), "{text}");
        let foot = line(&text, "Esc").replace(':', " ");
        assert!(
            foot.contains("I 설치") && foot.contains("i 다시 검색"),
            "{foot}"
        );
        press(&mut app, KeyCode::Enter);
        let text = draw_text(&mut app, 100, 24);
        line(&text, "ID: rip-app · cask");
        press(&mut app, KeyCode::Esc);
        assert!(!pane(&app).details());
    });
}

#[test]
fn packages_esc_goes_back_to_the_list_as_it_was() {
    let (_f, _s, _t, mut app) = searching();
    // select zsh, cursor on wget
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(under(&app), "wget");
    search_for(&mut app, "rip");
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Esc);
    assert_eq!(found(&app), ["zsh", "wget"]);
    assert_eq!(under(&app), "wget");
    assert_eq!(pane(&app).selected_count(), 1);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(pane(&app).selected_count(), 0, "it was zsh");
}

#[test]
fn packages_the_results_can_be_filtered_and_searched_again() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        search_for(&mut app, "rip");
        keys(&mut app, "/grep");
        assert_eq!(found(&app), ["ripgrep"]);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        assert_eq!(found(&app).len(), 3, "the filter goes first");
        // the old text, to edit
        press(&mut app, KeyCode::Char('i'));
        line(&draw_text(&mut app, 80, 24), "검색: rip_");
        keys(&mut app, "g");
        press(&mut app, KeyCode::Enter);
        answered(&mut app);
        assert_eq!(
            searches(&fake).last().unwrap(),
            "brew search --cask -- ripg"
        );
        line(&draw_text(&mut app, 80, 24), "/ripg");
        press(&mut app, KeyCode::Esc);
        assert_eq!(found(&app), ["zsh", "wget"]);
    });
}

#[test]
fn packages_esc_cancels_a_search_and_an_older_answer_is_dropped() {
    use std::sync::atomic::Ordering::SeqCst;
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        fake.hold.store(true, SeqCst);
        press(&mut app, KeyCode::Char('i'));
        keys(&mut app, "rip");
        press(&mut app, KeyCode::Enter);
        line(&draw_text(&mut app, 80, 24), "검색 중");
        wait_for(&mut app, "brew runs", |_| searches(&fake).len() == 1);
        // nothing is changed meanwhile
        press(&mut app, KeyCode::Char('d'));
        assert!(!pane(&app).checking());
        press(&mut app, KeyCode::Esc);
        assert!(!pane(&app).searching());
        wait_for(&mut app, "it stops", |_| fake.stopped.load(SeqCst) == 1);
        assert_eq!(found(&app), ["zsh", "wget"]);
        // a newer search takes the place of an older one
        press(&mut app, KeyCode::Char('i'));
        press(&mut app, KeyCode::Enter);
        wait_for(&mut app, "it runs", |_| searches(&fake).len() == 2);
        press(&mut app, KeyCode::Char('i'));
        keys(&mut app, "x");
        press(&mut app, KeyCode::Enter);
        wait_for(&mut app, "the older stops", |_| {
            fake.stopped.load(SeqCst) == 2
        });
        fake.hold.store(false, SeqCst);
        answered(&mut app);
        line(&draw_text(&mut app, 80, 24), "/ripx");
    });
}

#[test]
fn packages_keys_of_the_list_never_act_on_it_from_the_results() {
    with_lang(Lang::Ko, || {
        let (fake, shell, _t, mut app) = searching();
        press(&mut app, KeyCode::Char(' '));
        search_for(&mut app, "rip");
        let asked = fake.asked();
        for c in ['u', 'U', 'd', 'R', 'r', 'm', 's', '>', '='] {
            press(&mut app, KeyCode::Char(c));
            assert!(!pane(&app).checking() && !pane(&app).loading(), "{c}");
            line(&draw_text(&mut app, 80, 24), "Esc로 목록에");
        }
        assert_eq!(fake.asked(), asked);
        assert!(app.dialog.is_none() && shell.log().is_empty());
    });
}

#[test]
fn packages_nothing_found_not_searched_and_an_error_differ() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        let none = out(1, "", "Error: No formulae or casks found");
        *fake.found.lock().unwrap() = none;
        *fake.casks.lock().unwrap() = out(0, "", "");
        search_for(&mut app, "qq");
        let text = draw_text(&mut app, 120, 24);
        line(&text, "0개 찾음");
        line(&text, "찾은 패키지가 없음");
        search_for(&mut app, "");
        // (the old text was kept: clear it for Hangul)
        press(&mut app, KeyCode::Char('i'));
        for _ in 0..2 {
            press(&mut app, KeyCode::Backspace);
        }
        keys(&mut app, "한글");
        press(&mut app, KeyCode::Enter);
        answered(&mut app);
        let text = draw_text(&mut app, 120, 24);
        line(&text, "검색하지 않음");
        assert!(
            !text.contains("0개") && !text.contains("찾은 패키지가 없음"),
            "{text}"
        );
        *fake.found.lock().unwrap() = out(1, "", "Error: offline");
        search_for(&mut app, "a");
        let text = draw_text(&mut app, 120, 24);
        line(&text, "Error: offline");
        line(&text, "검색 실패");
        assert!(
            !text.contains("0개") && !text.contains("찾은 패키지가 없음"),
            "{text}"
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(found(&app), ["zsh", "wget"]);
    });
}

#[test]
fn packages_a_cut_result_gives_the_full_number() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        let many: String = (0..600).map(|i| format!("rip{i:03}\n")).collect();
        *fake.found.lock().unwrap() = out(0, &many, "");
        search_for(&mut app, "rip");
        let text = draw_text(&mut app, 100, 24);
        line(&text, "601개 중 500개");
        line(&text, "검색어를 더 입력하세요");
    });
}

#[test]
fn packages_capital_i_asks_and_after_the_install_the_cursor_is_on_the_new_one() {
    with_lang(Lang::Ko, || {
        let (fake, shell, _t, mut app) = searching();
        search_for(&mut app, "rip");
        press(&mut app, KeyCode::Down);
        assert_eq!(under(&app), "ripgrep");
        ask(&mut app, 'I');
        let text = draw_text(&mut app, 80, 24);
        line(&text, "패키지 설치");
        line(&text, "이 컴퓨터에서 실행");
        line(&text, "$ brew install --formula -- ripgrep");
        line(&text, "미리 확인하지 않음");
        // Enter alone cancels
        later();
        press(&mut app, KeyCode::Enter);
        run(&mut app);
        assert!(shell.log().is_empty() && app.dialog.is_none());
        assert_eq!(found(&app).len(), 3, "still the results");
        ask(&mut app, 'I');
        *fake.installed.lock().unwrap() = out(
            0,
            &crate::packages_run::fake::formulae(&[
                ("ripgrep", "14"),
                ("wget", "1.0"),
                ("zsh", "5.9"),
            ]),
            "",
        );
        yes(&mut app);
        run(&mut app);
        assert_eq!(
            shell.log(),
            [format!("{FAKE} install --formula -- ripgrep"), "key".into()]
        );
        read(&mut app);
        assert_eq!(found(&app), ["zsh", "ripgrep", "wget"]);
        assert_eq!(under(&app), "ripgrep");
    });
}

#[test]
fn packages_what_is_installed_is_left_out_of_an_install() {
    with_lang(Lang::Ko, || {
        let (_f, shell, _t, mut app) = searching();
        search_for(&mut app, "rip");
        press(&mut app, KeyCode::End);
        assert_eq!(under(&app), "wget");
        let text = told(&mut app, 'I');
        line(&text, "이미 설치되어 있음: wget");
        for _ in 0..3 {
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::Up);
        }
        press(&mut app, KeyCode::Home);
        for _ in 0..3 {
            if pane(&app).selected_count() < 3 {
                press(&mut app, KeyCode::Char(' '));
            }
        }
        ask(&mut app, 'I');
        let text = draw_text(&mut app, 80, 24);
        line(&text, "$ brew install --formula -- ripgrep");
        line(&text, "$ brew install --cask -- rip-app");
        line(&text, "이미 설치되어 뺌: wget");
        *shell.code.lock().unwrap() = 1;
        yes(&mut app);
        run(&mut app);
        assert_eq!(shell.log().len(), 2, "the first failure ends it");
        read(&mut app);
        let text = draw_text(&mut app, 160, 30);
        line(&text, "실행하지 않음: $ brew install --cask -- rip-app");
        line(&text, "패키지 · brew");
    });
}

#[test]
fn packages_a_name_no_command_takes_is_shown_and_never_installed() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        *fake.found.lock().unwrap() = out(0, "-rf\n", "");
        *fake.casks.lock().unwrap() = out(0, "", "");
        search_for(&mut app, "rf");
        assert_eq!(found(&app), ["-rf"]);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(pane(&app).selected_count(), 0);
        let text = told(&mut app, 'I');
        line(&text, "-rf");
        assert!(app.dialog.is_none());
    });
}

#[test]
fn packages_the_menu_hint_and_help_have_search_and_install() {
    with_lang(Lang::Ko, || {
        let (_f, _s, _t, mut app) = searching();
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("i 검색") || text.contains("i:검색"), "{text}");
        // I in the list says where it is
        press(&mut app, KeyCode::Char('I'));
        line(&draw_text(&mut app, 80, 24), "i로 검색");
        keys(&mut app, "\\i");
        keys(&mut app, "rip");
        press(&mut app, KeyCode::Enter);
        answered(&mut app);
        press(&mut app, KeyCode::Down);
        keys(&mut app, "\\I");
        wait_for(&mut app, "the question", asking);
        later();
        press(&mut app, KeyCode::Esc);
        let help = crate::screen::help_sections(&app.settings.keymap);
        let is = |r: &crate::help_table::Row| matches!(r, crate::help_table::Row::Pair { key, .. } if key == "i I");
        assert!(help.iter().any(|s| s.rows.iter().any(is)));
    });
}

#[test]
fn packages_the_hint_at_80_and_60_columns_has_search_and_ends_with_the_menu() {
    for (lang, wide, narrow) in [
        (
            Lang::Ko,
            "f:전체 /:거르기 u:업그레이드 d:삭제 i:검색 U:전부 r:다시 읽기 Esc:닫기 \\:메뉴",
            "/:거르기 u:업그레이드 d:삭제 i:검색 Esc:닫기 \\:메뉴",
        ),
        (
            Lang::En,
            "f:full /:filter u:upgrade d:remove i:search U:all r:reload Esc:close \\:menu",
            "/:filter u:upgrade d:remove i:search Esc:close \\:menu",
        ),
    ] {
        with_lang(lang, || {
            let (_f, _s, _t, mut app) = searching();
            // (its whole width)
            press(&mut app, KeyCode::Char('f'));
            for (width, want) in [(80, wide), (60, narrow)] {
                let text = draw_text(&mut app, width, 24);
                let hint = text.lines().find(|l| l.contains("Esc:")).unwrap();
                let hint = hint.split('│').find(|l| l.contains("Esc:")).unwrap();
                assert_eq!(hint.trim(), want, "{width}\n{text}");
            }
            search_for(&mut app, "rip");
            for width in [80, 60] {
                let text = draw_text(&mut app, width, 24);
                let hint = text.lines().find(|l| l.contains("Esc:")).unwrap();
                for want in ["I:", "i:", "\\:"] {
                    assert!(hint.contains(want), "{width} {want}\n{text}");
                }
            }
            press(&mut app, KeyCode::Esc);
            // without a leader key there is no menu to name
            app.settings.leader.keys.clear();
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("i:") && !text.contains("\\:"), "{text}");
        });
    }
}

#[test]
fn packages_a_search_waits_for_the_list() {
    use std::sync::atomic::Ordering::SeqCst;
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        fake.hold.store(true, SeqCst);
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('i'));
        assert!(!pane(&app).typing());
        line(&draw_text(&mut app, 80, 24), "목록을 읽는 중");
        fake.hold.store(false, SeqCst);
        read(&mut app);
    });
}

#[test]
fn packages_search_on_a_small_screen_keeps_the_line_being_typed() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        press(&mut app, KeyCode::Char('i'));
        keys(&mut app, "abcdefghijklmnopqrstuvwxyz한글끝");
        for (w, h) in [(80, 24), (30, 8), (20, 6)] {
            let text = draw_text(&mut app, w, h);
            assert!(text.contains("한글끝_"), "{w}x{h}\n{text}");
        }
        press(&mut app, KeyCode::Esc);
        *fake.found.lock().unwrap() = out(1, "", &"Error: long ".repeat(40));
        search_for(&mut app, "rip");
        for (w, h) in [(80, 24), (20, 6), (1, 1)] {
            draw_text(&mut app, w, h);
            press(&mut app, KeyCode::Enter);
            draw_text(&mut app, w, h);
        }
    });
}

#[test]
fn packages_an_install_on_a_server_names_it_and_without_a_terminal_is_copied() {
    with_lang(Lang::Ko, || {
        let fake = FakeBrew::brew(&[("zsh", "5.9")], &[]);
        let fake = {
            let mut f = fake;
            Arc::get_mut(&mut f).unwrap().host = Some("web1".into());
            f
        };
        *fake.found.lock().unwrap() = out(0, "ripgrep\n", "");
        let (_f, shell, _t, mut app) = changing_with(fake);
        search_for(&mut app, "rip");
        line(&draw_text(&mut app, 80, 24), "brew · web1 · /rip");
        ask(&mut app, 'I');
        line(&draw_text(&mut app, 80, 24), "서버 web1에서 실행");
        press(&mut app, KeyCode::Esc);
        app.dialog = None;
        app.log_in_without_a_terminal();
        press(&mut app, KeyCode::Char('I'));
        wait_for(&mut app, "the box", |a| a.dialog.is_some());
        line(
            &draw_text(&mut app, 80, 24),
            "brew install --formula -- ripgrep",
        );
        assert!(shell.log().is_empty() && !app.has_pending_run());
    });
}

/// A paste arrives as keys read in a burst: its line break ends nothing and
/// what follows it is dropped. In raw mode a line feed is Ctrl+J.
#[test]
fn packages_a_pasted_line_break_neither_searches_nor_runs_the_rest() {
    with_lang(Lang::Ko, || {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let feed = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        for line_break in [enter, feed] {
            let (fake, shell, _t, mut app) = searching();
            app.palette_paste_gap = Duration::from_millis(30);
            press(&mut app, KeyCode::Char('i'));
            let asked = fake.asked();
            app.burst = true;
            keys(&mut app, "rip");
            app.handle_key(line_break);
            keys(&mut app, "rm\\x I");
            app.handle_key(line_break);
            // the tail of a paste may be read on its own
            app.burst = false;
            keys(&mut app, "r");
            assert_eq!(fake.asked(), asked, "{line_break:?}");
            assert!(app.packages.is_some() && app.leader.is_none() && !asking(&app));
            assert!(draw_text(&mut app, 80, 24).contains("검색: rip_"));
            later();
            press(&mut app, KeyCode::Enter);
            answered(&mut app);
            assert_eq!(found(&app).len(), 3);
            assert!(shell.log().is_empty());
        }
    });
}

#[test]
fn packages_r_and_m_wait_for_a_search() {
    use std::sync::atomic::Ordering::SeqCst;
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        *fake.managers.lock().unwrap() = Ok(vec![Manager::Brew, Manager::Apt]);
        press(&mut app, KeyCode::Char('r'));
        read(&mut app);
        for searched_before in [false, true] {
            if searched_before {
                search_for(&mut app, "");
            }
            fake.hold.store(true, SeqCst);
            press(&mut app, KeyCode::Char('i'));
            if !searched_before {
                keys(&mut app, "rip");
            }
            press(&mut app, KeyCode::Enter);
            for c in ['r', 'm'] {
                press(&mut app, KeyCode::Char(c));
                assert!(pane(&app).searching() && !pane(&app).loading(), "{c}");
                line(&draw_text(&mut app, 80, 24), "검색 중 (Esc 취소)");
            }
            fake.hold.store(false, SeqCst);
            answered(&mut app);
        }
    });
}

#[test]
fn packages_installed_is_what_the_search_found_not_the_version_of_the_list() {
    with_lang(Lang::Ko, || {
        let fake = FakeBrew::brew(&[("noversion", ""), ("gone", "9.9")], &[]);
        *fake.found.lock().unwrap() = out(0, "gone\nnoversion\n", "");
        *fake.listed.lock().unwrap() = "noversion\n".into();
        let (_f, _s, _t, mut app) = changing_with(fake);
        search_for(&mut app, "o");
        let text = draw_text(&mut app, 80, 24);
        assert!(line(&text, "noversion").contains(" 예 "), "{text}");
        // (the row alone: the panel behind may say 29.9G free)
        let gone = line(&text, "gone");
        assert!(gone.contains("아니오") && !gone.contains("9.9"), "{text}");
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        ask(&mut app, 'I');
        let text = draw_text(&mut app, 80, 24);
        line(&text, "$ brew install --formula -- gone");
        line(&text, "이미 설치되어 뺌: noversion");
    });
}

#[test]
fn packages_chosen_rows_the_filter_hides_are_counted_in_the_title() {
    with_lang(Lang::Ko, || {
        let (_f, _s, _t, mut app) = searching();
        for results in [false, true] {
            if results {
                search_for(&mut app, "rip");
            }
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Char(' '));
            let title = |app: &App| crate::packages_view::title_text(pane(app), 200);
            assert!(!title(&app).contains("숨김"), "{}", title(&app));
            keys(&mut app, "/zzz");
            assert!(title(&app).contains("선택 2, 숨김 2"), "{}", title(&app));
            press(&mut app, KeyCode::Esc);
        }
    });
}

#[test]
fn packages_backspace_on_an_empty_search_line_keeps_it_open() {
    let (_f, _s, _t, mut app) = searching();
    press(&mut app, KeyCode::Char('i'));
    press(&mut app, KeyCode::Backspace);
    keys(&mut app, "r");
    assert!(pane(&app).typing() && !pane(&app).loading());
}

/// A paste read in pieces: its line break comes alone, soon after the key
/// before it, and is no Enter. The rest comes later than the paste gap.
#[test]
fn packages_a_line_break_read_on_its_own_within_the_paste_gap_does_not_search() {
    with_lang(Lang::Ko, || {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let feed = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        for line_break in [enter, feed] {
            let (fake, shell, _t, mut app) = searching();
            app.palette_paste_gap = Duration::from_millis(30);
            press(&mut app, KeyCode::Char('i'));
            later();
            app.burst = true;
            keys(&mut app, "lib");
            app.burst = false;
            after_ms(2);
            app.handle_key(line_break);
            after_ms(40);
            for c in "rip d u I".chars() {
                press(&mut app, KeyCode::Char(c));
                after_ms(1);
            }
            assert!(pane(&app).search_line(), "{line_break:?}");
            assert!(!pane(&app).searching() && !pane(&app).checking());
            app.tick();
            assert!(searches(&fake).is_empty() && !asking(&app));
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("검색: librip d u I_"), "{text}");
            later();
            press(&mut app, KeyCode::Enter);
            answered(&mut app);
            assert_eq!(
                searches(&fake),
                [
                    "brew search --formula -- libripdui",
                    "brew search --cask -- libripdui"
                ]
            );
            assert!(!asking(&app) && shell.log().is_empty());
        }
    });
}

/// Keys closer together than the paste gap, outside a text field, are a
/// paste: none of them asks for a change, the first one neither.
#[test]
fn packages_pasted_keys_outside_a_text_field_ask_for_nothing() {
    with_lang(Lang::Ko, || {
        for paste in ["ud", "du", "Uz", "zu", "zd", "zU", "zR"] {
            let (_f, shell, _t, mut app) = changing();
            app.palette_paste_gap = Duration::from_millis(30);
            for c in paste.chars() {
                press(&mut app, KeyCode::Char(c));
                after_ms(1);
            }
            assert!(!pane(&app).checking(), "{paste}");
            app.tick();
            assert!(!asking(&app) && shell.log().is_empty(), "{paste}");
            // after a pause it is a person's key
            later();
            ask(&mut app, 'u');
        }
    });
}

#[test]
fn packages_a_pasted_capital_i_over_the_results_installs_nothing() {
    let (_f, _s, _t, mut app) = searching();
    search_for(&mut app, "rip");
    app.palette_paste_gap = Duration::from_millis(30);
    later();
    press(&mut app, KeyCode::Char('z'));
    after_ms(1);
    press(&mut app, KeyCode::Char('I'));
    assert!(!pane(&app).checking());
    later();
    ask(&mut app, 'I');
}

/// A pasted leader key opens no menu whose next key would ask.
#[test]
fn packages_a_pasted_leader_key_opens_no_menu() {
    for paste in ["z\\u", "zz\\d", "\\uz"] {
        let (_f, shell, _t, mut app) = changing();
        app.palette_paste_gap = Duration::from_millis(30);
        for c in paste.chars() {
            press(&mut app, KeyCode::Char(c));
            after_ms(1);
        }
        assert!(app.leader.is_none(), "{paste}");
        assert!(app.tool_lead.is_none(), "{paste}");
        assert!(!pane(&app).checking(), "{paste}");
        app.tick();
        assert!(!asking(&app) && shell.log().is_empty(), "{paste}");
    }
}

/// Only text soon after text is a paste: a key soon after an arrow held down
/// is a person's. (Up at the top: the cursor stays on the one with an update.)
#[test]
fn packages_a_key_soon_after_an_arrow_is_not_a_paste() {
    let (_f, _s, _t, mut app) = changing();
    app.palette_paste_gap = Duration::from_millis(30);
    later();
    press(&mut app, KeyCode::Up);
    after_ms(1);
    ask(&mut app, 'u');
}

/// Keys read in a burst after a slow screen, or over ssh, carry a paste on
/// but start none.
#[test]
fn packages_a_burst_starts_no_paste() {
    let (_f, _s, _t, mut app) = changing();
    app.palette_paste_gap = Duration::from_millis(30);
    app.palette_settle = Duration::from_millis(700);
    later();
    press(&mut app, KeyCode::Char('z'));
    after_ms(300);
    app.burst = true;
    press(&mut app, KeyCode::Char('u'));
    app.burst = false;
    wait_for(&mut app, "the question", asking);
}

/// As the other text fields: AltGr makes text, and Ctrl+M is Enter.
#[test]
fn packages_the_search_line_takes_altgr_text_and_the_old_ctrl_chords() {
    with_lang(Lang::Ko, || {
        let (fake, _s, _t, mut app) = searching();
        press(&mut app, KeyCode::Char('i'));
        assert!(app.typing_text());
        let altgr = KeyModifiers::ALT | KeyModifiers::SHIFT;
        app.handle_key(KeyEvent::new(KeyCode::Char('€'), altgr));
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("검색: €_"), "{text}");
        keys(&mut app, "rip");
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL));
        answered(&mut app);
        assert_eq!(searches(&fake).len(), 2);
    });
}

#[test]
fn packages_the_mouse_goes_to_a_row() {
    let (_fake, _t, mut app) = open();
    super::mouse::rows_take_the_cursor(&mut app, 2);
}

fn audited(app: &mut App) {
    press(app, KeyCode::Char('A'));
    // brew's, the first time in a window: what is sent is asked about
    if app
        .packages
        .as_ref()
        .is_some_and(PackagesPane::asks_to_send)
    {
        // (a yes counts once the question is on the screen)
        draw_text(app, 100, 24);
        press(app, KeyCode::Char('y'));
    }
    wait_for(app, "the audit", |a| {
        a.packages.as_ref().is_some_and(|p| !p.searching())
    });
}

const WGET_IS_BAD: &str = r#"{"findings":[{"formula":"wget","version":"1.0","vulnerabilities":[{"id":"CVE-7","severity":"HIGH","summary":"bad","fixed_versions":["1.1"]}],"patched":[]}],"skipped_formulae":[],"checked":2,"complete":true}"#;

fn says(fake: &FakeBrew, code: i32, stdout: &str, stderr: &str) {
    *fake.vulns.lock().unwrap() = crate::packages_run::fake::out(code, stdout, stderr);
}

#[test]
fn packages_a_shows_what_has_a_known_vulnerability_and_esc_goes_back() {
    with_lang(Lang::Ko, || {
        let (fake, _t, mut app) = open();
        // brew ends with 1 when it found something
        says(&fake, 1, WGET_IS_BAD, "");
        audited(&mut app);
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("취약점 · brew"), "{text}");
        assert!(text.contains("1개에 있음"), "{text}");
        assert!(text.contains("HIGH CVE-7 bad"), "{text}");
        assert!(!text.contains("zsh"), "{text}");
        assert!(!text.contains("I:설치"), "{text}");
        // installing is for what a search found
        press(&mut app, KeyCode::Char('I'));
        assert!(!asking(&app));
        press(&mut app, KeyCode::Esc);
        assert!(draw_text(&mut app, 100, 24).contains("zsh"));
    });
}

#[test]
fn packages_an_audit_that_found_nothing_or_failed_is_not_said_to_be_clean() {
    let shown = |code, stdout: &str, stderr: &str| {
        let (fake, _t, mut app) = open();
        says(&fake, code, stdout, stderr);
        audited(&mut app);
        draw_text(&mut app, 120, 24)
    };
    with_lang(Lang::Ko, || {
        let clean = shown(0, r#"{"findings":[],"checked":2,"complete":true}"#, "");
        assert!(
            clean.contains("2개에서 알려진 취약점을 찾지 못함"),
            "{clean}"
        );
        let part = shown(
            1,
            r#"{"findings":[],"checked":1,"skipped_formulae":["zsh"],"complete":false}"#,
            "",
        );
        assert!(part.contains("다 검사하지 못함"), "{part}");
        assert!(part.contains("zsh"), "{part}");
        assert!(!part.contains("찾지 못함"), "{part}");
        for failed in [
            shown(1, "", "Error: Unknown command: brew vulns"),
            shown(1, "", "Error: offline"),
            shown(0, "not json", ""),
        ] {
            assert!(failed.contains("검사 실패"), "{failed}");
            assert!(!failed.contains("찾지 못함"), "{failed}");
        }
        assert!(shown(1, "", "Error: Unknown command: brew vulns").contains("brew update"));
    });
}

#[test]
fn packages_winget_has_no_audit_and_runs_nothing() {
    with_lang(Lang::Ko, || {
        let fake = FakeBrew::winget(&[&["Git", "Git.Git", "2.0", ""]]);
        let (_f, _t, mut app) = env();
        app.packages_local = Some(fake.clone());
        app.panel_action(Action::Packages);
        read(&mut app);
        let before = fake.asked();
        audited(&mut app);
        let text = draw_text(&mut app, 100, 24);
        assert!(
            text.contains("winget은 취약점 검사를 지원하지 않음"),
            "{text}"
        );
        assert_eq!(fake.asked(), before);
    });
}

#[test]
fn packages_nothing_is_sent_to_osv_without_a_yes() {
    with_lang(Lang::Ko, || {
        let (fake, _t, mut app) = open();
        says(&fake, 1, WGET_IS_BAD, "");
        let before = fake.asked();
        press(&mut app, KeyCode::Char('A'));
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("OSV.dev"), "{text}");
        // Enter, the key pressed without reading, is no yes
        press(&mut app, KeyCode::Enter);
        app.tick();
        assert_eq!(fake.asked(), before);
        assert!(!draw_text(&mut app, 100, 24).contains("OSV.dev"));
        // nor is Esc, which answers the question and leaves the window open
        press(&mut app, KeyCode::Char('A'));
        press(&mut app, KeyCode::Esc);
        app.tick();
        assert!(app.packages.is_some());
        assert!(!app.packages.as_ref().unwrap().searching());
        assert_eq!(fake.asked(), before);
        audited(&mut app);
        assert_eq!(fake.asked(), before + 1);
        // once said yes in this window, it is not asked again
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('A'));
        assert!(
            !app.packages
                .as_ref()
                .is_some_and(PackagesPane::asks_to_send)
        );
    });
}

#[test]
fn packages_a_yes_to_osv_is_kept_and_a_no_is_asked_again() {
    let asks = |app: &App| {
        app.packages
            .as_ref()
            .is_some_and(PackagesPane::asks_to_send)
    };
    let dir = TempDir::new().unwrap();
    let kept = dir.path().join("cache").join("osv-send");
    // a new window of a new run, over the same cache folder
    let fresh = || {
        let (fake, t, mut app) = env();
        app.packages_consent = Some(kept.clone());
        app.panel_action(Action::Packages);
        read(&mut app);
        says(&fake, 1, WGET_IS_BAD, "");
        (fake, t, app)
    };
    let (_f, _t, mut app) = fresh();
    for no in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('n')] {
        press(&mut app, KeyCode::Char('A'));
        assert!(asks(&app), "{no:?}");
        press(&mut app, no);
    }
    let (fake, _t, mut app) = fresh();
    assert!(!kept.exists());
    let before = fake.asked();
    audited(&mut app);
    assert_eq!(fake.asked(), before + 1);
    assert!(kept.exists());
    let (fake, _t, mut app) = fresh();
    let before = fake.asked();
    press(&mut app, KeyCode::Char('A'));
    assert!(!asks(&app));
    wait_for(&mut app, "the audit", |a| {
        a.packages.as_ref().is_some_and(|p| !p.searching())
    });
    assert_eq!(fake.asked(), before + 1);
    // taking it back is deleting the file
    std::fs::remove_file(&kept).unwrap();
    let (_f, _t, mut app) = fresh();
    press(&mut app, KeyCode::Char('A'));
    assert!(asks(&app));
}

#[test]
fn packages_offline_mode_asks_osv_nothing_not_even_with_a_kept_yes() {
    with_lang(Lang::Ko, || {
        let dir = TempDir::new().unwrap();
        let kept = dir.path().join("osv-send");
        std::fs::write(&kept, "").unwrap();
        let (fake, _t, mut app) = env();
        app.packages_consent = Some(kept);
        app.panel_action(Action::Packages);
        read(&mut app);
        says(&fake, 1, WGET_IS_BAD, "");
        let before = fake.asked();
        // turned on while the window is open
        app.settings.offline = true;
        app.settle_offline();
        press(&mut app, KeyCode::Char('A'));
        app.tick();
        let pane = app.packages.as_ref().unwrap();
        assert!(!pane.asks_to_send() && !pane.searching());
        assert_eq!(fake.asked(), before);
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("offline_mode"), "{text}");
        app.settings.offline = false;
        app.settle_offline();
        press(&mut app, KeyCode::Char('A'));
        assert!(app.packages.as_ref().unwrap().searching());
        // turned on while it is being asked
        app.settings.offline = true;
        app.settle_offline();
        assert!(!app.packages.as_ref().unwrap().searching());
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("offline_mode"), "{text}");
    });
}

/// A reload in its window would ask Microsoft's servers.
#[test]
fn packages_offline_mode_leaves_winget_for_what_else_is_there() {
    with_lang(Lang::Ko, || {
        let fake = FakeBrew::winget(&[&["Git", "Git.Git", "2.0", ""]]);
        let (_f, _t, mut app) = env();
        app.packages_local = Some(fake.clone());
        app.panel_action(Action::Packages);
        read(&mut app);
        app.settle_offline();
        let manager = |app: &App| app.packages.as_ref().unwrap().manager();
        assert_eq!(manager(&app), Some(Manager::Winget), "it is off");
        let before = fake.asked();
        app.settings.offline = true;
        app.settle_offline();
        read(&mut app);
        press(&mut app, KeyCode::Char('r'));
        read(&mut app);
        let text = draw_text(&mut app, 100, 24);
        assert!(!text.contains("Git.Git"), "{text}");
        assert!(text.contains("offline_mode"), "{text}");
        assert_eq!(fake.asked(), before);
        app.panel_action(Action::Packages);
        assert!(app.packages.is_none());

        // npm's list is on this computer
        *fake.managers.lock().unwrap() = Ok(vec![Manager::Winget, Manager::Npm]);
        let list = r#"{"dependencies":{"semver":{"version":"7.0.0"}}}"#;
        fake.npm_says(" ls ", crate::packages_run::fake::out(0, list, ""));
        app.panel_action(Action::Packages);
        read(&mut app);
        assert_eq!(manager(&app), Some(Manager::Npm));
        assert!(!app.packages.as_ref().unwrap().several());
        let asked = fake.asked.lock().unwrap().join("|");
        assert_eq!(asked.matches("winget list").count(), 1, "{asked}");
    });
}

/// Turned on over an open question of npm: its yes would fetch from the
/// public registry.
#[test]
fn packages_offline_mode_takes_back_npm_s_question() {
    let fake = FakeBrew::npm(&[("semver", "7.0.0")], &[]);
    let (_f, _t, mut app) = env();
    app.packages_local = Some(fake.clone());
    app.panel_action(Action::Packages);
    read(&mut app);
    for (key, stays) in [('u', false), ('d', true)] {
        app.settings.offline = false;
        app.settle_offline();
        press(&mut app, KeyCode::Char(key));
        wait_for(&mut app, "the question", |a| a.dialog.is_some());
        app.settings.offline = true;
        app.settle_offline();
        assert_eq!(app.dialog.is_some(), stays, "{key}");
    }
}

/// The same of uv, whose index is not known.
#[test]
fn packages_offline_mode_takes_back_uv_s_question() {
    let fake = FakeBrew::py(crate::packages::Manager::Uv, "black v24.2.0\n- black\n");
    let (_f, _t, mut app) = env();
    app.packages_local = Some(fake.clone());
    app.panel_action(Action::Packages);
    read(&mut app);
    for (key, stays) in [('u', false), ('d', true)] {
        app.settings.offline = false;
        app.settle_offline();
        press(&mut app, KeyCode::Char(key));
        wait_for(&mut app, "the question", |a| a.dialog.is_some());
        app.settings.offline = true;
        app.settle_offline();
        assert_eq!(app.dialog.is_some(), stays, "{key}");
    }
}

/// An old pipx may fetch a pip to remove, too; and the keys under the window
/// are those it has.
#[test]
fn packages_offline_mode_takes_back_an_old_pipx_s_removal() {
    const LIST: &str = r#"{"venvs": {"black": {"metadata": {"main_package":
{"package_or_url": "black", "package_version": "24.2.0"}}}}}"#;
    with_lang(Lang::Ko, || {
        for (version, stays) in [("1.4.3\n", false), ("1.18.8\n", true)] {
            let fake = FakeBrew::py(crate::packages::Manager::Pipx, LIST);
            let said = crate::packages_run::fake::out(0, version, "");
            fake.npm_says("pipx --version", said);
            let (_f, _t, mut app) = env();
            app.packages_local = Some(fake.clone());
            app.panel_action(Action::Packages);
            read(&mut app);
            let keys = app.tool_hint(crate::toolwin::Kind::Packages, 200);
            assert!(!keys.contains("색인") && !keys.contains("취약점"), "{keys}");
            press(&mut app, KeyCode::Char('d'));
            wait_for(&mut app, "the question", |a| a.dialog.is_some());
            app.settings.offline = true;
            app.settle_offline();
            assert_eq!(app.dialog.is_some(), stays, "{version}");
            let text = draw_text(&mut app, 120, 24);
            assert_eq!(text.contains("offline_mode"), !stays, "{text}");
            // (the reason is not the one of an upgrade: the unknown index)
            assert!(!text.contains("uv가 묻는"), "{text}");
        }
    });
}

/// The question about npm's registry is guarded as the one about OSV.dev.
#[test]
fn packages_the_menu_s_y_is_no_yes_to_npm_s_registry() {
    use crate::leader::Cmd;
    let fake = FakeBrew::npm(&[("semver", "7.0.0")], &[("semver", "7.8.6")]);
    let (_f, _t, mut app) = env();
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    app.packages_local = Some(fake.clone());
    app.panel_action(Action::Packages);
    read(&mut app);
    let before = fake.asked();
    let asks = |app: &App| app.packages.as_ref().unwrap().asks_to_send();
    press(&mut app, KeyCode::Char('R'));
    assert!(asks(&app));
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_none() && !asks(&app));
    press(&mut app, KeyCode::Char('R'));
    // on the screen: the key itself would be a yes now
    draw_text(&mut app, 100, 24);
    app.packages_command(Cmd::Letter('y'));
    app.tick();
    assert!(!asks(&app) && !app.packages.as_ref().unwrap().searching());
    assert_eq!(fake.asked(), before);
    // nor is one that comes with the `R`, as pasted text does
    later();
    app.palette_paste_gap = Duration::from_millis(30);
    press(&mut app, KeyCode::Char('R'));
    assert!(asks(&app));
    draw_text(&mut app, 100, 24);
    after_ms(1);
    press(&mut app, KeyCode::Char('y'));
    app.tick();
    assert!(!app.packages.as_ref().unwrap().searching());
    assert_eq!(fake.asked(), before);
}

/// `\` opens no menu over the question: its `y` (copy the name) is no yes.
#[test]
fn packages_the_menu_s_y_is_no_yes_to_osv() {
    use crate::leader::Cmd;
    let dir = TempDir::new().unwrap();
    let kept = dir.path().join("osv-send");
    let (fake, _t, mut app) = env();
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    app.packages_consent = Some(kept.clone());
    app.panel_action(Action::Packages);
    read(&mut app);
    says(&fake, 1, WGET_IS_BAD, "");
    let before = fake.asked();
    let nothing_left = |app: &mut App| {
        app.tick();
        let pane = app.packages.as_ref().unwrap();
        assert!(!pane.searching() && !pane.asks_to_send());
        assert_eq!(fake.asked(), before);
        assert!(!kept.exists());
    };
    press(&mut app, KeyCode::Char('A'));
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_none());
    press(&mut app, KeyCode::Char('y'));
    nothing_left(&mut app);
    // nor a `y` that comes as a menu's entry
    press(&mut app, KeyCode::Char('A'));
    // (on the screen: the key itself would be a yes now)
    draw_text(&mut app, 100, 24);
    app.packages_command(Cmd::Letter('y'));
    nothing_left(&mut app);
    // nor one that comes with the `A`, as pasted text does
    later();
    app.palette_paste_gap = Duration::from_millis(30);
    press(&mut app, KeyCode::Char('A'));
    draw_text(&mut app, 100, 24);
    after_ms(1);
    press(&mut app, KeyCode::Char('y'));
    app.tick();
    assert!(!app.packages.as_ref().unwrap().searching());
    assert_eq!(fake.asked(), before);
    assert!(!kept.exists());
}

/// Half of the smallest screen that shows two panels: the names come first.
#[test]
fn packages_the_smallest_half_has_room_for_the_names() {
    with_lang(Lang::Ko, || {
        let (_f, _s, _t, mut app) = searching();
        let text = draw_text(&mut app, 80, 24);
        for want in ["이름", "설치됨", "새 버전"] {
            line(&text, want);
        }
        assert!(
            !text.contains("종류") && !text.contains("formula"),
            "{text}"
        );
        search_for(&mut app, "rip");
        let text = draw_text(&mut app, 80, 24);
        assert!(line(&text, "rip-app").contains("cask"), "{text}");
        assert!(!text.contains("설명"), "{text}");
        // the whole screen has it all
        press(&mut app, KeyCode::Char('f'));
        let text = draw_text(&mut app, 80, 24);
        for want in ["이름", "설치됨", "설명", "종류"] {
            line(&text, want);
        }
    });
}

/// The window about a new version of hdir would take the answer.
#[test]
fn packages_question_about_sending_keeps_the_new_version_window_away() {
    let fake = FakeBrew::brew(&[("zsh", "5.9")], &[]);
    let (_f, _t, mut app) = env();
    app.packages_local = Some(fake.clone());
    app.panel_action(Action::Packages);
    read(&mut app);
    assert!(app.new_version_may_ask(), "over the list it may");
    press(&mut app, KeyCode::Char('A'));
    assert!(app.packages.as_ref().unwrap().asks_to_send());
    assert!(!app.new_version_may_ask());
    press(&mut app, KeyCode::Char('n'));
    assert!(app.new_version_may_ask());
}

// ---- what does not work now is dim, and says why (HDIR-431)

const WHY_LETTERS: [char; 11] = ['u', 'U', 'd', 'R', 'I', 'm', 'a', 'A', 'i', 'y', 's'];

fn why(app: &App, c: char) -> Option<String> {
    app.why_not_cmd(Context::Packages, crate::leader::Cmd::Letter(c))
}

fn why_details(app: &App) -> Option<String> {
    let enter = crate::leader::Cmd::Action(Action::Enter);
    app.why_not_cmd(Context::Packages, enter)
}

/// The reason of each letter of [`WHY_LETTERS`], then of the details.
#[track_caller]
fn why_check(app: &App, state: &str, want: [Option<&str>; 12]) {
    for (c, want) in WHY_LETTERS.iter().zip(want) {
        assert_eq!(why(app, *c).as_deref(), want, "{state}: {c}");
    }
    let f8 = app.why_not_cmd(Context::Packages, crate::leader::Cmd::Key(8));
    assert_eq!(f8.as_deref(), want[2], "{state}: F8 is `d`");
    assert_eq!(why_details(app).as_deref(), want[11], "{state}: details");
}

#[test]
fn why_not_the_packages_menu_table() {
    with_lang(Lang::Ko, || {
        const SEARCH_FIRST: Option<&str> = Some("설치는 i로 검색한 결과에서 I");
        const ONE: Option<&str> = Some("다른 패키지 관리자가 없음");
        let (_f, _t, mut app) = open();
        let n = None;
        why_check(
            &app,
            "a newer one",
            [n, n, n, n, SEARCH_FIRST, ONE, n, n, n, n, n, n],
        );
        press(&mut app, KeyCode::Down);
        let current = Some("새 버전이 없음: wget");
        why_check(
            &app,
            "up to date",
            [current, n, n, n, SEARCH_FIRST, ONE, n, n, n, n, n, n],
        );
        // a change being worked out (no tick: nothing comes of it)
        press(&mut app, KeyCode::Char('d'));
        let w = Some("앞의 확인이 아직 끝나지 않음");
        why_check(&app, "checking", [w, w, w, w, w, ONE, n, n, n, n, n, n]);

        let (_f, _t, mut app) = env();
        app.packages_local = Some(FakeBrew::brew(&[], &[]));
        app.panel_action(Action::Packages);
        let l = Some("읽는 중…");
        why_check(&app, "loading", [l, l, l, l, l, l, n, l, l, l, n, l]);
        read(&mut app);
        let e = Some("설치된 패키지가 없음");
        why_check(
            &app,
            "empty",
            [e, n, e, n, SEARCH_FIRST, ONE, n, n, n, e, n, e],
        );
    });
}

#[test]
fn why_not_a_dim_packages_entry_only_says_why_and_a_bright_one_works() {
    with_lang(Lang::Ko, || {
        let (_f, _t, mut app) = env();
        app.packages_local = Some(FakeBrew::brew(&[], &[]));
        app.panel_action(Action::Packages);
        read(&mut app);
        for key in ['u', 'd', 'm', 'I', 'y'] {
            let why = why(&app, key).expect("dim");
            press(&mut app, KeyCode::Char('\\'));
            press(&mut app, KeyCode::Char(key));
            assert!(app.dialog.is_none(), "{key}");
            let text = draw_text(&mut app, 120, 30);
            // (the line above the list is where a key's answer goes)
            assert!(text.contains(&format!("! {why}")), "{key}: {why}\n{text}");
            assert!(!app.packages.as_ref().unwrap().checking(), "{key}");
        }
        let (_f, _t, mut app) = open();
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char('d'));
        assert!(app.packages.as_ref().unwrap().checking(), "worked out");
    });
}

/// The text of a run that failed is not what a key on no row may take away.
#[test]
fn a_key_on_no_row_leaves_what_the_last_run_said() {
    with_lang(Lang::Ko, || {
        let (_f, _t, mut app) = env();
        app.packages_local = Some(FakeBrew::brew(&[], &[]));
        app.panel_action(Action::Packages);
        read(&mut app);
        let pane = app.packages.as_mut().unwrap();
        pane.after_run(vec!["brew uninstall: 실패 '한 글'".into()], None);
        read(&mut app);
        for code in [
            KeyCode::Enter,
            KeyCode::Char('y'),
            KeyCode::Char('d'),
            KeyCode::Char('i'),
            KeyCode::Esc,
        ] {
            press(&mut app, code);
            let text = draw_text(&mut app, 120, 30);
            assert!(text.contains("실패 '한 글'"), "{code:?}\n{text}");
        }
    });
}

#[test]
fn a_reload_while_the_list_is_read_keeps_what_was_said() {
    with_lang(Lang::Ko, || {
        let (_f, _t, mut app) = env();
        app.panel_action(Action::Packages);
        let pane = app.packages.as_mut().unwrap();
        pane.tell(vec!["앞에서 한 말".into()]);
        assert!(pane.loading());
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(why(&app, 'r'), None);
        read(&mut app);
        let text = draw_text(&mut app, 120, 30);
        assert!(text.contains("앞에서 한 말"), "{text}");
    });
}
