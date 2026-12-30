//! HDIR-268: the update check in the app. The server, the clock and the
//! terminal are fakes.

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::launcher::Launcher;
use crate::update::tests::{Fake, env};
use std::cell::Cell;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

#[path = "offline_offer_tests.rs"]
mod offline_offer;

#[path = "go_on_tests.rs"]
mod go_on;

#[path = "new_copy_tests.rs"]
mod new_copy;

#[path = "news_tests.rs"]
mod news;

/// (a real one could be on the computer that runs the tests)
const BREW: &str = "/opt/no homebrew/Cellar/hdir/0.1.1/bin/hdir";
const PLAIN: &str = "/usr/local/bin/hdir";

fn formula(v: &str) -> String {
    format!("url \"https://x/refs/tags/v{v}.tar.gz\"")
}

thread_local! {
    static NOW: Cell<u64> = const { Cell::new(1_000_000) };
}

fn clock() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(NOW.get())
}

#[derive(Default)]
struct Shell {
    log: Mutex<Vec<String>>,
    code: Mutex<i32>,
}

impl Launcher for Shell {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("an update uses run_shell")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("an update owns the terminal")
    }
    fn wait_key(&self) {
        self.log.lock().unwrap().push("key".into());
    }
    fn run_shell(&self, argv: &[OsString], _: &Path) -> Result<i32, String> {
        self.log.lock().unwrap().push(crate::update::shown(argv));
        Ok(*self.code.lock().unwrap())
    }
}

struct T {
    dir: TempDir,
    _cfg: TempDir,
    app: App,
    server: Arc<Fake>,
    shell: Arc<Shell>,
}

/// An app running 0.1.1 from `exe`, with `config.toml`; `change` alters the
/// environment before it is turned on.
fn setup_with(
    exe: &str,
    server: Arc<Fake>,
    config: &str,
    change: impl FnOnce(&mut crate::update::Env),
) -> T {
    let dir = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    fs::write(cfg.path().join("config.toml"), config).unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.palette_paste_gap = Duration::ZERO;
    app.palette_settle = Duration::ZERO;
    app.clock = clock;
    let shell = Arc::new(Shell::default());
    app.launcher = shell.clone();
    let mut e = env(dir.path(), server.clone(), exe);
    change(&mut e);
    app.enable_updates(e);
    // the window by itself has tests of its own (`by_itself`)
    app.update.as_mut().unwrap().idle_wait = Duration::MAX;
    T {
        dir,
        _cfg: cfg,
        app,
        server,
        shell,
    }
}

fn setup(exe: &str, body: &str) -> T {
    setup_with(exe, Fake::answering(body), "", |_| {})
}

/// Told on the status line, as before the window.
fn on_status(exe: &str, body: &str) -> T {
    let config = "[update]\nnotify = \"status\"\n";
    setup_with(exe, Fake::answering(body), config, |_| {})
}

thread_local! {
    static MS: Cell<u64> = const { Cell::new(1_000_000) };
    static BASE: Instant = Instant::now();
}

fn mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(MS.get())
}

/// The monotonic clock goes on.
fn pass(ms: u64) {
    MS.set(MS.get() + ms);
}

/// The window comes by itself; nothing was pressed for a while.
fn may_come(mut t: T) -> T {
    t.app.mono = mono;
    t.app.mono_epoch = mono();
    t.app.update.as_mut().unwrap().idle_wait = Duration::from_secs(2);
    pass(2_000);
    t
}

fn by_itself(exe: &str, body: &str) -> T {
    may_come(setup(exe, body))
}

/// Another start of the same installation, with the same cache folder.
fn started_again(t: &T, exe: &str, body: &str) -> T {
    let state = t.dir.path().join("상태 'x'").join("update-check");
    may_come(setup_with(exe, Fake::answering(body), "", |e| {
        e.state = Some(state)
    }))
}

/// The window about a new version: its lines, its buttons, the chosen one.
fn told(app: &App) -> Option<(Vec<String>, Vec<String>, usize)> {
    match &app.dialog {
        Some((
            Dialog::Choice {
                message,
                options,
                selected,
                ..
            },
            PendingAction::NewVersion(_),
        )) => Some((message.clone(), options.clone(), *selected)),
        _ => None,
    }
}

/// What the cache folder keeps, once it is written.
fn kept_quiet(t: &T, until: &str) {
    let file = t.dir.path().join("상태 'x'").join("update-quiet-formula");
    let start = Instant::now();
    loop {
        let text = fs::read_to_string(&file).unwrap_or_default();
        if text.starts_with(until) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{text:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Tick until no check is under way, nor the look at what other hdir told.
fn settle(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if !app.update_checking() && !app.update_claiming() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "check timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn press(app: &mut App, c: char) {
    app.handle_key(key(KeyCode::Char(c), KeyEventKind::Press));
}

/// `\ U`, then whatever the check brings.
fn ask(app: &mut App) {
    press(app, '\\');
    press(app, 'U');
    settle(app);
}

fn status(app: &App) -> String {
    app.status.clone().unwrap_or_default()
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..h {
        let mut skip = 0;
        for x in 0..w {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let s = buf[(x, y)].symbol();
            skip = unicode_width::UnicodeWidthStr::width(s).saturating_sub(1);
            out.push_str(s);
        }
        out.push('\n');
    }
    out
}

fn dialog_text(app: &App) -> String {
    match &app.dialog {
        Some((Dialog::Confirm { message, .. }, _)) => message.join("\n"),
        other => panic!("no question: {:?}", other.is_some()),
    }
}

fn run_update(t: &mut T) -> Vec<String> {
    assert!(t.app.has_pending_run(), "{}", status(&t.app));
    let shell = t.shell.clone();
    t.app.run_pending(move |go| {
        shell.log.lock().unwrap().push("suspend".into());
        Ok(go())
    });
    t.shell.log.lock().unwrap().clone()
}

#[test]
fn an_app_checks_nothing_unless_start_up_turns_it_on() {
    with_lang(Lang::En, || {
        let (_t, mut app) = fixture();
        app.tick();
        assert!(app.update.is_none());
        app.panel_action(Action::Update);
        assert!(app.update.is_none() && app.dialog.is_none());
        assert!(status(&app).contains("not available"), "{}", status(&app));
        // the real start-up's preparation does not turn it on either
        let crate::startup::Prepared::Run(launch) = crate::startup::prepare(Vec::new(), false)
        else {
            panic!("expected Run");
        };
        assert!(launch.app.update.is_none());
    });
}

#[test]
fn a_newer_version_is_told_once_and_marked() {
    with_lang(Lang::Ko, || {
        let mut t = on_status(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        assert!(
            status(&t.app).contains("새 버전 0.1.3"),
            "{}",
            status(&t.app)
        );
        assert!(t.app.dialog.is_none(), "no question by itself");
        let classic = screen(&mut t.app, 80, 24);
        assert!(classic.contains("↑0.1.3"), "{classic}");
        // the mark never cuts a message for itself
        t.app.status = Some("가".repeat(38));
        let full = screen(&mut t.app, 80, 24);
        assert!(
            !full.contains('↑') && full.contains(&"가".repeat(38)),
            "{full}"
        );
        t.app.status = None;
        t.app.tick();
        assert_eq!(t.app.status, None, "told once");
        t.app.mode = Mode::Dev;
        let dev = screen(&mut t.app, 80, 24);
        let head = dev.lines().next().unwrap();
        assert!(head.contains("↑0.1.3"), "{head}");
    });
}

#[test]
fn the_notice_waits_for_a_free_status_line() {
    with_lang(Lang::Ko, || {
        let mut t = on_status(BREW, &formula("0.1.3"));
        t.app.status = Some("다른 말".into());
        settle(&mut t.app);
        assert_eq!(status(&t.app), "다른 말");
        t.app.status = None;
        t.app.tick();
        assert!(status(&t.app).contains("0.1.3"));
    });
}

#[test]
fn an_unknown_installation_is_given_the_release_page() {
    with_lang(Lang::Ko, || {
        let mut t = on_status(PLAIN, "0.1.3");
        settle(&mut t.app);
        assert!(
            status(&t.app).contains(crate::update::RELEASES_URL),
            "{}",
            status(&t.app)
        );
        ask(&mut t.app);
        assert!(matches!(t.app.dialog, Some((_, PendingAction::Notice))));
        assert!(dialog_text(&t.app).contains(crate::update::RELEASES_URL));
        press(&mut t.app, 'y');
        assert!(!t.app.has_pending_run());
    });
}

#[test]
fn a_failed_or_old_answer_is_silent() {
    for body in ["offline?", "0.1.1", "0.0.9"] {
        let mut t = setup(PLAIN, body);
        settle(&mut t.app);
        assert_eq!(t.app.status, None, "{body}");
        assert!(!screen(&mut t.app, 80, 24).contains('↑'), "{body}");
    }
}

#[test]
fn check_off_and_the_variable_make_no_request_but_the_action_works() {
    with_lang(Lang::En, || {
        let off_by_config = setup_with(
            BREW,
            Fake::answering(&formula("0.1.3")),
            "[update]\ncheck = false\n",
            |_| {},
        );
        let off_by_env = setup_with(BREW, Fake::answering(&formula("0.1.3")), "", |e| {
            e.off = true;
        });
        for mut t in [off_by_config, off_by_env] {
            settle(&mut t.app);
            assert_eq!((t.server.curls(), t.app.status.clone()), (0, None));
            ask(&mut t.app);
            assert_eq!(t.server.curls(), 1);
            assert!(dialog_text(&t.app).contains("0.1.3"));
        }
    });
}

#[test]
fn it_checks_again_after_the_interval_and_not_before() {
    let mut t = setup_with(
        PLAIN,
        Fake::answering("0.1.1"),
        "[update]\ninterval_hours = 2\n",
        |_| {},
    );
    let start = NOW.get();
    settle(&mut t.app);
    assert_eq!(t.server.curls(), 1);
    NOW.set(start + 2 * 3600 - 1);
    settle(&mut t.app);
    assert_eq!(t.server.curls(), 1);
    NOW.set(start + 2 * 3600);
    settle(&mut t.app);
    assert_eq!(t.server.curls(), 2);
    // the clock went back: still checked
    NOW.set(start - 90_000);
    settle(&mut t.app);
    assert_eq!(t.server.curls(), 3);
    NOW.set(start);
}

#[test]
fn a_failed_check_is_tried_again_in_a_quarter_of_an_hour() {
    let mut t = setup(PLAIN, "offline?");
    let start = NOW.get();
    settle(&mut t.app);
    NOW.set(start + 15 * 60 - 1);
    settle(&mut t.app);
    assert_eq!(t.server.curls(), 1);
    NOW.set(start + 15 * 60);
    settle(&mut t.app);
    assert_eq!(t.server.curls(), 2);
    NOW.set(start);
}

#[test]
fn a_question_that_does_not_show_the_whole_command_is_not_answered_with_yes() {
    let mut t = setup(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    ask(&mut t.app);
    for (w, h) in [(80, 6), (24, 8)] {
        screen(&mut t.app, w, h);
        press(&mut t.app, 'y');
        assert!(t.app.dialog.is_some(), "{w}x{h}");
        assert!(t.app.pending_update.is_none(), "{w}x{h}");
    }
    screen(&mut t.app, 80, 24);
    press(&mut t.app, 'y');
    assert!(t.app.dialog.is_none() && t.app.pending_update.is_some());
}

#[test]
fn the_question_shows_versions_and_commands_and_runs_them_on_yes() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.3"));
        *t.server.version.lock().unwrap() = Some("hdir 0.1.3\n".into());
        settle(&mut t.app);
        ask(&mut t.app);
        let text = dialog_text(&t.app);
        for want in [
            "0.1.3",
            "0.1.1",
            "brew update",
            "brew upgrade hunchulchoi/tap/hdir",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(!text.contains("작업"), "{text}");
        let shot = screen(&mut t.app, 80, 24);
        assert!(shot.contains("brew upgrade hunchulchoi/tap/hdir"), "{shot}");
        press(&mut t.app, 'y');
        assert_eq!(
            run_update(&mut t),
            [
                "suspend",
                "brew update",
                "brew upgrade hunchulchoi/tap/hdir",
                "key"
            ]
        );
        assert!(status(&t.app).contains("다시 시작"), "{}", status(&t.app));
        let asked = t.server.calls.lock().unwrap().last().cloned().unwrap();
        // as a path: Windows joins with the other separator
        assert_eq!(Path::new(&asked[0]), Path::new("/opt/no homebrew/bin/hdir"));
        assert_eq!(asked[1..], [OsString::from("--version")]);
        assert!(!screen(&mut t.app, 80, 24).contains('↑'));
    });
}

#[test]
fn a_package_manager_that_left_the_old_version_is_not_called_updated() {
    with_lang(Lang::Ko, || {
        for (printed, want) in [
            (Some("hdir 0.1.1\n"), "아직 새 버전이 없음"),
            (Some("hdir 0.1.2\n"), "아직 새 버전이 없음"),
            (None, "확인하지 못"),
        ] {
            let mut t = setup(BREW, &formula("0.1.3"));
            *t.server.version.lock().unwrap() = printed.map(String::from);
            settle(&mut t.app);
            ask(&mut t.app);
            press(&mut t.app, 'y');
            assert_eq!(run_update(&mut t).len(), 4, "both commands ran");
            let said = status(&t.app);
            assert!(said.contains(want), "{printed:?}: {said}");
            assert!(!said.contains("설치함"), "{said}");
            // still to be had: the mark stays and the action asks again
            assert!(screen(&mut t.app, 80, 24).contains("↑0.1.3"));
            ask(&mut t.app);
            assert!(dialog_text(&t.app).contains("brew update"));
        }
    });
}

#[test]
fn a_failed_command_stops_there_and_says_so() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        ask(&mut t.app);
        press(&mut t.app, 'y');
        *t.shell.code.lock().unwrap() = 1;
        assert_eq!(run_update(&mut t), ["suspend", "brew update", "key"]);
        assert!(status(&t.app).contains("실패"), "{}", status(&t.app));
        assert!(screen(&mut t.app, 80, 24).contains("↑0.1.3"));
    });
}

#[test]
fn no_runs_nothing() {
    let mut t = setup(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    ask(&mut t.app);
    press(&mut t.app, 'n');
    assert!(t.app.dialog.is_none() && !t.app.has_pending_run());
}

#[test]
fn without_a_newer_version_the_action_checks_now_and_says() {
    with_lang(Lang::Ko, || {
        let mut t = setup(PLAIN, "0.1.1");
        settle(&mut t.app);
        ask(&mut t.app);
        assert_eq!(t.server.curls(), 2, "checked now, not the kept answer");
        assert!(status(&t.app).contains("최신"), "{}", status(&t.app));
        *t.server.body.lock().unwrap() = None;
        ask(&mut t.app);
        assert!(status(&t.app).contains("확인하지 못"), "{}", status(&t.app));
        assert!(t.app.dialog.is_none());
    });
}

#[test]
fn a_key_pressed_while_checking_keeps_the_question_away() {
    with_lang(Lang::Ko, || {
        let mut t = setup_with(BREW, Fake::answering(&formula("0.1.3")), "", |e| {
            e.off = true;
        });
        press(&mut t.app, '\\');
        press(&mut t.app, 'U');
        t.app.handle_key(key(KeyCode::Down, KeyEventKind::Press));
        settle(&mut t.app);
        assert!(t.app.dialog.is_none());
        assert!(status(&t.app).contains("\\ U"), "{}", status(&t.app));
    });
}

/// A task that changes something, until the sender is dropped.
fn busy(app: &mut App) -> std::sync::mpsc::Sender<()> {
    let (hold, rx) = std::sync::mpsc::channel::<()>();
    app.task = Some(BgTask::spawn(BgKind::TrashPurge { panel: 0 }, move || {
        let _ = rx.recv_timeout(Duration::from_secs(60));
        BgResult::TrashPurge(PurgeReport::default(), Ok(Vec::new()))
    }));
    hold
}

const AFTER_JOBS: &str = "작업이 끝나면 업데이트할 수 있습니다";

#[test]
fn update_is_refused_while_a_job_runs() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        let _hold = busy(&mut t.app);
        ask(&mut t.app);
        assert!(t.app.dialog.is_none());
        let shot = screen(&mut t.app, 100, 30);
        assert!(shot.contains(AFTER_JOBS), "{shot}");
        assert!(shot.contains("휴지통 비우기"), "{shot}");
        assert!(!shot.contains("모두 취소하고 끝내기"), "{shot}");
    });
}

/// The check's answer asks by itself: a job that started meanwhile refuses.
#[test]
fn update_is_refused_when_a_job_starts_during_the_check() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.3"));
        press(&mut t.app, '\\');
        press(&mut t.app, 'U');
        assert!(t.app.dialog.is_none() && t.app.update_checking());
        let _hold = busy(&mut t.app);
        settle(&mut t.app);
        assert!(t.app.dialog.is_none());
        let shot = screen(&mut t.app, 100, 30);
        assert!(shot.contains(AFTER_JOBS), "{shot}");
    });
}

#[test]
fn update_is_refused_when_the_answer_comes_after_a_job_started() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        ask(&mut t.app);
        let _hold = busy(&mut t.app);
        press(&mut t.app, 'y');
        assert!(!t.app.has_pending_run());
        let shot = screen(&mut t.app, 100, 30);
        assert!(shot.contains(AFTER_JOBS), "{shot}");
    });
}

#[test]
fn update_is_refused_just_before_it_would_run() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        ask(&mut t.app);
        press(&mut t.app, 'y');
        assert!(t.app.has_pending_run());
        let _hold = busy(&mut t.app);
        t.app
            .run_pending(|_| panic!("no command runs while a job does"));
        assert!(!t.app.has_pending_run(), "it is not kept for later");
        assert!(t.shell.log.lock().unwrap().is_empty());
        let shot = screen(&mut t.app, 100, 30);
        assert!(shot.contains(AFTER_JOBS), "{shot}");
    });
}

/// Commands that are only shown replace nothing: a job is no reason to
/// refuse.
#[test]
fn an_update_that_only_shows_commands_is_not_refused() {
    with_lang(Lang::Ko, || {
        for (exe, body, windows) in [
            ("/home/me/.cargo/bin/hdir", "0.1.3", true),
            (PLAIN, "0.1.3", false),
        ] {
            let mut t = setup_with(exe, Fake::answering(body), "", |e| {
                e.windows = windows;
            });
            settle(&mut t.app);
            let _hold = busy(&mut t.app);
            ask(&mut t.app);
            assert!(
                matches!(t.app.dialog, Some((_, PendingAction::Notice))),
                "{exe}: {}",
                screen(&mut t.app, 100, 30)
            );
            assert!(!screen(&mut t.app, 100, 30).contains(AFTER_JOBS));
        }
    });
}

#[test]
fn a_check_for_a_new_version_is_not_refused() {
    with_lang(Lang::Ko, || {
        let mut t = setup(BREW, &formula("0.1.1"));
        settle(&mut t.app);
        let _hold = busy(&mut t.app);
        press(&mut t.app, '\\');
        press(&mut t.app, 'U');
        assert!(!screen(&mut t.app, 100, 30).contains(AFTER_JOBS));
        settle(&mut t.app);
        assert!(status(&t.app).contains("최신"), "{}", status(&t.app));
        assert!(!screen(&mut t.app, 100, 30).contains(AFTER_JOBS));
    });
}

#[test]
fn the_mark_for_a_new_version_stays_while_a_job_runs() {
    let mut t = setup(BREW, &formula("0.1.3"));
    let _hold = busy(&mut t.app);
    settle(&mut t.app);
    assert!(screen(&mut t.app, 80, 24).contains('↑'));
}

#[test]
fn a_command_that_cannot_run_here_is_only_shown() {
    with_lang(Lang::En, || {
        let cargo = "/home/me/.cargo/bin/hdir";
        let mut t = setup_with(cargo, Fake::answering("0.1.3"), "", |e| e.windows = true);
        settle(&mut t.app);
        ask(&mut t.app);
        assert!(matches!(t.app.dialog, Some((_, PendingAction::Notice))));
        let text = dialog_text(&t.app);
        assert!(text.contains("--tag v0.1.3"), "{text}");
        press(&mut t.app, 'y');
        assert!(!t.app.has_pending_run());
    });
}

#[test]
fn quitting_does_not_wait_for_a_check_and_stops_it() {
    let server = Arc::new(Fake {
        hang: Some(Duration::from_secs(20)),
        ..Fake::default()
    });
    let mut t = setup_with(PLAIN, server, "", |_| {});
    t.app.tick();
    assert!(t.app.update_checking());
    let start = Instant::now();
    t.app.terminate();
    assert_eq!(crate::startup::finish(&mut t.app, None, Ok(())), 0);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(t.server.stopped.load(std::sync::atomic::Ordering::SeqCst));
    let _ = &t.dir;
}

#[test]
fn the_palette_and_the_leader_menu_offer_it_without_a_key_of_its_own() {
    with_lang(Lang::Ko, || {
        let km = crate::keymap::Keymap::preset("mdir").unwrap();
        assert!(km.keys_for(Context::Panel, Action::Update).is_empty());
        let root = crate::leader::Leader::default_menu(Context::Panel).unwrap();
        assert_eq!(root.get('U').map(|i| i.text()).as_deref(), Some("업데이트"));
        assert_eq!(
            crate::palette::offer(Action::Update),
            crate::palette::Offer::Yes
        );
        assert!(crate::palette::ORDER.contains(&Action::Update));
        assert_eq!(Action::from_name("update"), Some(Action::Update));
        let help = crate::help_table::to_lines(&crate::screen::help_sections(&km));
        assert!(help.iter().any(|l| l.contains("check = false")), "{help:?}");
    });
}

/// Its own formula, in the box of the window; and no copy starts meanwhile,
/// however it came to wait.
#[test]
fn the_window_from_homebrew_updates_itself_in_its_box() {
    with_lang(Lang::Ko, || {
        let exe = "/opt/no homebrew/Cellar/hdir-gui/0.1.1/bin/hdir-gui";
        let mut t = setup_with(exe, Fake::answering(&formula("0.1.3")), "", |_| {});
        let app = &mut t.app;
        app.log_in_without_a_terminal();
        let starts = super::box_tests::fake_starts(app);
        settle(app);
        ask(app);
        let text = dialog_text(app);
        assert!(text.contains("업데이트할까요?"), "{text}");
        press(app, 'y');
        assert!(app.work_in_a_box());
        for (i, want) in ["brew update", "brew upgrade hunchulchoi/tap/hdir-gui"]
            .into_iter()
            .enumerate()
        {
            super::shell_tests::until(app, |_| starts.lock().unwrap().len() > i);
            super::shell_tests::until(app, |a| a.box_takes_text());
            assert!(app.box_is_alone());
            let (start, seen) = &starts.lock().unwrap()[i];
            let argv: Vec<_> = start.argv.iter().map(|a| a.to_string_lossy()).collect();
            assert!(argv.join(" ").ends_with(want), "{argv:?}");
            let shown = screen(app, 100, 30);
            assert!(app.box_text().contains(want), "{}", app.box_text());
            assert!(shown.contains("hdir 업데이트"), "{shown}");
            seen.exits(0);
        }
        super::shell_tests::until(app, |a| a.box_waits_for_a_key());
        screen(app, 100, 30);
        app.handle_event(Event::Key(key(KeyCode::Enter, KeyEventKind::Press)));
        super::shell_tests::until(app, |a| !a.box_is_open());
        assert!(!app.box_is_alone());
        assert!(
            t.shell.log.lock().unwrap().is_empty(),
            "not by the launcher"
        );
    });
}

/// Windows locks both programs of the folder while one of them runs.
#[test]
fn a_winget_install_is_told_to_close_both_programs() {
    with_lang(Lang::Ko, || {
        let exe = "/x/WinGet/Packages/hunchulchoi.hdir_s/hdir.exe";
        let list = r#"[{"type":"dir","name":"99.0.0"}]"#;
        let mut t = setup_with(exe, Fake::answering(list), "", |e| e.windows = true);
        settle(&mut t.app);
        ask(&mut t.app);
        let text = dialog_text(&t.app);
        for want in [
            "hdir와 hdir-gui를 모두 닫은 뒤 실행하세요:",
            "winget upgrade --id hunchulchoi.hdir",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
    });
}

#[test]
fn the_program_that_did_not_answer_is_named() {
    with_lang(Lang::Ko, || {
        for name in ["hdir", "hdir-gui"] {
            let exe = format!("/opt/no homebrew/Cellar/{name}/0.1.1/bin/{name}");
            let mut t = setup(&exe, &formula("0.1.3"));
            *t.server.version.lock().unwrap() = None;
            settle(&mut t.app);
            ask(&mut t.app);
            press(&mut t.app, 'y');
            run_update(&mut t);
            let want = format!(": {name} --version으로 확인하세요");
            assert!(status(&t.app).contains(&want), "{}", status(&t.app));
        }
    });
}

#[test]
fn offline_mode_never_asks_for_a_new_version() {
    with_lang(Lang::Ko, || {
        let config = "offline_mode = true\n[update]\ncheck = true\n";
        let mut t = setup_with(BREW, Fake::answering(&formula("0.1.2")), config, |_| {});
        for _ in 0..3 {
            t.app.tick();
            assert!(!t.app.update_checking());
            NOW.set(NOW.get() + 24 * 3600);
        }
        // nor when asked to
        ask(&mut t.app);
        assert!(
            status(&t.app).contains("offline_mode"),
            "{}",
            status(&t.app)
        );
        assert!(t.app.dialog.is_none());
        assert_eq!(t.server.curls(), 0);
        let text = screen(&mut t.app, 120, 24);
        assert!(text.contains("오프라인"), "{text}");
    });
}

/// Read `config.toml` again with this text.
fn reload(t: &mut T, config: &str) {
    fs::write(t._cfg.path().join("config.toml"), config).unwrap();
    t.app.reload_config();
    let start = Instant::now();
    while t.app.task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "not read");
        t.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Turned on by a reload while a check is under way: that is killed. A file
/// that cannot be parsed keeps the settings, but not the line about this.
#[test]
fn offline_mode_ends_a_check_under_way() {
    for config in ["offline_mode = true\n", "offline_mode = true\n[ui\n"] {
        let server = Arc::new(Fake {
            hang: Some(Duration::from_secs(60)),
            ..Fake::default()
        });
        let mut t = setup_with(BREW, server, "", |_| {});
        t.app.tick();
        assert!(t.app.update_checking());
        reload(&mut t, config);
        assert!(!t.app.update_checking(), "{config}");
        assert!(t.server.stopped.load(std::sync::atomic::Ordering::SeqCst));
        for _ in 0..3 {
            t.app.tick();
            assert!(!t.app.update_checking(), "{config}");
        }
        // off again it is made up for
        reload(&mut t, "");
        t.app.tick();
        assert!(t.app.update_checking());
        assert!(!t.server.stopped.load(std::sync::atomic::Ordering::SeqCst));
        crate::update::System::stop(&*t.server);
    }
}

#[test]
fn offline_mode_takes_back_the_question_about_an_update() {
    let mut t = setup(BREW, &formula("0.1.2"));
    t.app.tick();
    settle(&mut t.app);
    ask(&mut t.app);
    assert!(matches!(&t.app.dialog, Some((_, PendingAction::Update(_)))));
    reload(&mut t, "offline_mode = true\n");
    assert!(t.app.dialog.is_none());
    assert!(
        status(&t.app).contains("offline_mode"),
        "{}",
        status(&t.app)
    );
    assert!(!t.app.update_mark().unwrap().contains("0.1.2"));
}

/// Said yes to just before: nothing runs.
#[test]
fn offline_mode_runs_no_update_that_was_said_yes_to() {
    let mut t = setup(BREW, &formula("0.1.2"));
    t.app.tick();
    settle(&mut t.app);
    ask(&mut t.app);
    t.app.handle_key(key(KeyCode::Enter, KeyEventKind::Press));
    assert!(t.app.pending_update.is_some());
    t.app.settings.offline = true;
    assert!(t.app.update_work().is_none());
    assert!(t.app.pending_update.is_none());
}

#[test]
fn a_newer_version_opens_a_window_by_itself() {
    with_lang(Lang::Ko, || {
        let mut t = by_itself(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        let (lines, buttons, chosen) = told(&t.app).expect("the window");
        let text = lines.join("\n");
        for part in [
            "새 버전 0.1.3 (지금 0.1.1)",
            "brew update",
            "brew upgrade hunchulchoi/tap/hdir",
            "releases/tag/v0.1.3",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(buttons, ["업데이트(u)", "나중에(l)", "이 버전 건너뛰기(s)"]);
        assert_eq!(chosen, 1, "Enter alone installs nothing");
        let drawn = screen(&mut t.app, 80, 24);
        assert!(drawn.contains("이 버전 건너뛰기(s)"), "{drawn}");
        assert!(drawn.contains("↑0.1.3"), "{drawn}");
        pass(700);
        t.app.handle_key(key(KeyCode::Enter, KeyEventKind::Press));
        assert!(t.app.dialog.is_none() && !t.app.has_pending_run());
        assert!(status(&t.app).contains("\\ U"), "{}", status(&t.app));
    });
}

#[test]
fn update_in_that_window_runs_the_commands() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    screen(&mut t.app, 80, 24);
    pass(700);
    press(&mut t.app, 'u');
    assert!(t.app.dialog.is_none());
    *t.server.version.lock().unwrap() = Some("hdir 0.1.3\n".into());
    let log = run_update(&mut t);
    assert!(log.iter().any(|l| l.contains("brew upgrade")), "{log:?}");
    // the new one is there: nothing more to say
    for _ in 0..3 {
        t.app.tick();
    }
    assert!(told(&t.app).is_none());
}

/// Half of the commands are not on the screen: they are not agreed to.
#[test]
fn update_in_that_window_needs_a_screen_that_shows_the_commands() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    screen(&mut t.app, 80, 7);
    pass(700);
    press(&mut t.app, 'u');
    assert!(told(&t.app).is_some());
    assert!(!t.app.has_pending_run());
    // later and the other buttons agree to no command
    press(&mut t.app, 'l');
    assert!(t.app.dialog.is_none());
}

/// What is typed, held or pasted when it comes was meant for something else.
#[test]
fn keys_on_their_way_do_not_answer_that_window() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    // "sudo ls⏎" at a common speed
    for c in "sudo ls".chars() {
        press(&mut t.app, c);
        assert!(told(&t.app).is_some(), "{c}");
        pass(200);
    }
    let enter = key(KeyCode::Enter, KeyEventKind::Press);
    t.app.handle_key(enter);
    assert!(told(&t.app).is_some());
    // a paste, however long the window was there
    pass(5_000);
    t.app.burst = true;
    for c in ['s', 'u', 'l'] {
        press(&mut t.app, c);
    }
    t.app.handle_key(enter);
    t.app.burst = false;
    // a letter that is no button starts the wait over; a held key is none
    pass(5_000);
    press(&mut t.app, 'x');
    press(&mut t.app, 's');
    pass(5_000);
    t.app
        .handle_key(key(KeyCode::Char('s'), KeyEventKind::Repeat));
    assert!(told(&t.app).is_some());
    kept_quiet(&t, &format!("{} 0.1.3", NOW.get() + 86_400));
    // an arrow and Enter right after it are an answer
    pass(300);
    t.app.handle_key(key(KeyCode::Right, KeyEventKind::Press));
    t.app.handle_key(enter);
    assert!(t.app.dialog.is_none());
    kept_quiet(&t, &format!("{} 0.1.3", u64::MAX));
}

/// Two hdir of one installation, open side by side.
#[test]
fn one_of_the_hdir_that_run_tells_it() {
    let start = NOW.get();
    let mut one = by_itself(BREW, &formula("0.1.3"));
    // it has found the version too, but something was in its way
    let mut two = started_again(&one, BREW, &formula("0.1.3"));
    let late = two.app.mono;
    two.app.update.as_mut().unwrap().idle_wait = Duration::MAX;
    settle(&mut two.app);
    settle(&mut one.app);
    assert!(told(&one.app).is_some());
    two.app.update.as_mut().unwrap().idle_wait = Duration::ZERO;
    assert_eq!(late(), mono());
    settle(&mut two.app);
    assert!(told(&two.app).is_none(), "the other one tells it");
    pass(700);
    press(&mut one.app, 's');
    kept_quiet(&one, &format!("{} 0.1.3", u64::MAX));
    // the day of the other is over: what was said to the first one counts
    NOW.set(start + 86_401);
    settle(&mut two.app);
    assert!(told(&two.app).is_none());
    kept_quiet(&one, &format!("{} 0.1.3", u64::MAX));
    NOW.set(start);
}

/// Something came up between the look at the file and the window.
#[test]
fn a_window_that_was_kept_away_comes_later() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    while !t.app.update_claiming() {
        assert!(told(&t.app).is_none());
        t.app.tick();
    }
    t.app.handle_key(key(KeyCode::Down, KeyEventKind::Press));
    kept_quiet(&t, &format!("{} 0.1.3", NOW.get() + 120));
    for _ in 0..3 {
        t.app.tick();
        assert!(told(&t.app).is_none());
    }
    pass(2_000);
    settle(&mut t.app);
    assert!(told(&t.app).is_some(), "its own mark does not keep it away");
    kept_quiet(&t, &format!("{} 0.1.3", NOW.get() + 86_400));
}

/// One that claimed it and then never opened its window.
#[test]
fn a_claim_without_a_window_is_no_secret() {
    let start = NOW.get();
    let mut one = by_itself(BREW, &formula("0.1.3"));
    while !one.app.update_claiming() {
        one.app.tick();
    }
    kept_quiet(&one, &format!("{} 0.1.3", start + 120));
    one.app.settings.update.check = false;
    let mut two = started_again(&one, BREW, &formula("0.1.3"));
    settle(&mut two.app);
    one.app.tick();
    assert!(told(&one.app).is_none() && told(&two.app).is_none());
    NOW.set(start + 120);
    pass(2_000);
    settle(&mut two.app);
    assert!(told(&two.app).is_some());
    // switched on again: its old claim is none any more, it was told
    kept_quiet(&one, &format!("{} 0.1.3", start + 120 + 86_400));
    one.app.settings.update.check = true;
    settle(&mut one.app);
    assert!(told(&one.app).is_none());
    NOW.set(start);
}

/// A check that is due at the same time reads the file first.
#[test]
fn a_claim_is_answered_also_when_the_check_was_faster() {
    let start = NOW.get();
    let mut t = by_itself(BREW, &formula("0.1.3"));
    while !t.app.update_claiming() {
        t.app.tick();
    }
    let answer = t.app.hang_the_claim();
    kept_quiet(&t, &format!("{} 0.1.3", start + 120));
    // the check brings what the claim itself has written
    t.app.update.as_mut().unwrap().read_back(start + 120);
    t.app.tick();
    answer.send(None).unwrap();
    t.app.tick();
    assert!(!t.app.update_claiming());
    assert!(told(&t.app).is_some(), "its own mark does not keep it away");
    // the same with a "never" of another one
    let mut t = by_itself(BREW, &formula("0.1.3"));
    while !t.app.update_claiming() {
        t.app.tick();
    }
    let answer = t.app.hang_the_claim();
    t.app.update.as_mut().unwrap().read_back(u64::MAX);
    t.app.tick();
    answer.send(Some(u64::MAX)).unwrap();
    t.app.tick();
    assert!(!t.app.update_claiming() && told(&t.app).is_none());
}

/// The folder of the shared file does not answer.
#[test]
fn a_claim_that_hangs_holds_the_window_up_for_seconds_only() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    while !t.app.update_claiming() {
        t.app.tick();
    }
    let hangs = t.app.hang_the_claim();
    pass(4_900);
    t.app.tick();
    assert!(told(&t.app).is_none());
    pass(100);
    t.app.tick();
    assert!(told(&t.app).is_some());
    drop(hangs);
}

/// A click that came too early chooses nothing for a later Enter.
#[test]
fn an_early_click_on_a_button_leaves_the_choice() {
    for button in ["업데이트(u)", "이 버전 건너뛰기(s)"] {
        let mut t = by_itself(BREW, &formula("0.1.3"));
        settle(&mut t.app);
        let at = super::mouse::find(&mut t.app, button);
        pass(500);
        super::mouse::click_unseen(&mut t.app, at);
        assert_eq!(told(&t.app).unwrap().2, 1, "{button}");
        assert!(status(&t.app).contains("잠시 뒤"), "{}", status(&t.app));
        pass(1_000);
        t.app.handle_key(key(KeyCode::Enter, KeyEventKind::Press));
        assert!(t.app.dialog.is_none() && !t.app.has_pending_run());
        kept_quiet(&t, &format!("{} 0.1.3", NOW.get() + 86_400));
    }
    // a later one is the answer
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    let at = super::mouse::find(&mut t.app, "이 버전 건너뛰기(s)");
    pass(1_000);
    super::mouse::click_unseen(&mut t.app, at);
    assert!(t.app.dialog.is_none());
    kept_quiet(&t, &format!("{} 0.1.3", u64::MAX));
}

#[test]
fn later_is_a_day_also_for_the_next_start() {
    let start = NOW.get();
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    t.app.handle_key(key(KeyCode::Esc, KeyEventKind::Press));
    assert!(t.app.dialog.is_none());
    kept_quiet(&t, &format!("{} 0.1.3", start + 86_400));
    for _ in 0..3 {
        t.app.tick();
        assert!(told(&t.app).is_none(), "not again");
    }
    let mut next = started_again(&t, BREW, &formula("0.1.3"));
    NOW.set(start + 86_399);
    settle(&mut next.app);
    assert!(told(&next.app).is_none(), "the next start is quiet");
    assert!(screen(&mut next.app, 80, 24).contains("↑0.1.3"));
    // the day is over, in the hdir that stayed open too
    NOW.set(start + 86_401);
    pass(2_000);
    settle(&mut t.app);
    assert!(told(&t.app).is_some());
    // a newer one than that is told at once (a check of the
    // last ten minutes would be used again)
    NOW.set(start + 87_100);
    let mut newer = started_again(&t, BREW, &formula("0.1.4"));
    settle(&mut newer.app);
    assert!(told(&newer.app).is_some());
    NOW.set(start);
}

#[test]
fn a_skipped_version_is_never_told_again_but_can_be_asked_for() {
    let start = NOW.get();
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    pass(700);
    press(&mut t.app, 's');
    assert!(t.app.dialog.is_none());
    kept_quiet(&t, &format!("{} 0.1.3", u64::MAX));
    NOW.set(start + 40 * 86_400);
    let mut next = started_again(&t, BREW, &formula("0.1.3"));
    settle(&mut next.app);
    assert!(told(&next.app).is_none());
    ask(&mut next.app);
    assert!(matches!(
        next.app.dialog,
        Some((_, PendingAction::Update(_)))
    ));
    // asking does not take the "never" back
    press(&mut next.app, 'n');
    kept_quiet(&next_dir(&t, next), &format!("{} 0.1.3", u64::MAX));
    NOW.set(start);
}

/// `next` with the folder of `t`, whose cache it uses.
fn next_dir(t: &T, next: T) -> T {
    let dir = tempfile::tempdir().unwrap();
    let from = t.dir.path().join("상태 'x'");
    let to = dir.path().join("상태 'x'");
    fs::create_dir(&to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
    T { dir, ..next }
}

/// Not between two keys, nor over anything that is open or runs.
#[test]
fn the_window_waits_until_nothing_is_in_its_way() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    let down = key(KeyCode::Down, KeyEventKind::Press);
    t.app.handle_key(down);
    let after = |t: &mut T, ms: u64| {
        pass(ms);
        settle(&mut t.app);
        told(&t.app).is_some()
    };
    assert!(!after(&mut t, 1_900));
    t.app.handle_key(down);
    assert!(!after(&mut t, 1_900), "a key starts the wait over");
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 3,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    t.app.handle_event(Event::Mouse(wheel));
    assert!(!after(&mut t, 1_900), "so does the wheel");
    let drag = MouseEvent {
        kind: MouseEventKind::Drag(crossterm::event::MouseButton::Left),
        ..wheel
    };
    t.app.handle_event(Event::Mouse(drag));
    assert!(!after(&mut t, 1_900), "and dragging, wherever it began");
    let esc = key(KeyCode::Esc, KeyEventKind::Press);
    // the leader menu, a typed command
    for c in ['\\', ':'] {
        press(&mut t.app, c);
        assert!(!after(&mut t, 5_000), "{c}");
        t.app.handle_key(esc);
    }
    // a running job
    let hold = busy(&mut t.app);
    assert!(!after(&mut t, 5_000));
    drop(hold);
    let start = Instant::now();
    while !after(&mut t, 5_000) {
        assert!(start.elapsed() < Duration::from_secs(30), "never told");
        // what the end of the job says is closed first
        if t.app.dialog.is_some() {
            t.app.handle_key(esc);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Where the commands cannot run from here there is no button for them.
#[test]
fn an_installation_without_a_command_gets_the_page_in_the_window() {
    with_lang(Lang::Ko, || {
        let mut t = by_itself(PLAIN, "0.1.3");
        settle(&mut t.app);
        let (lines, buttons, chosen) = told(&t.app).expect("the window");
        assert!(lines.iter().any(|l| l == crate::update::RELEASES_URL));
        assert_eq!(
            (buttons.join("|"), chosen),
            ("나중에(l)|이 버전 건너뛰기(s)".into(), 0)
        );
        // a low screen hides no command here: every button answers
        screen(&mut t.app, 80, 7);
        pass(700);
        press(&mut t.app, 's');
        assert!(t.app.dialog.is_none() && !t.app.has_pending_run());
        assert!(status(&t.app).contains("다시 알리지 않음"));
    });
}

#[test]
fn no_window_by_itself_when_the_check_is_off_or_after_asking() {
    let start = NOW.get();
    let mut t = by_itself(BREW, &formula("0.1.3"));
    t.app.settings.update.check = false;
    ask(&mut t.app);
    press(&mut t.app, 'n');
    NOW.set(start + 90_000);
    pass(5_000);
    settle(&mut t.app);
    assert!(told(&t.app).is_none(), "the check is off");
    NOW.set(start);
    let mut t = by_itself(BREW, &formula("0.1.3"));
    ask(&mut t.app);
    press(&mut t.app, 'n');
    pass(5_000);
    settle(&mut t.app);
    assert!(told(&t.app).is_none(), "it was just shown");
    // one that was refused showed nothing
    let mut t = setup(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    t = may_come(t);
    let hold = busy(&mut t.app);
    press(&mut t.app, '\\');
    press(&mut t.app, 'U');
    assert!(t.app.update.as_ref().unwrap().not_quiet());
    drop(hold);
}

#[test]
fn offline_mode_takes_back_the_window_too() {
    let mut t = by_itself(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    assert!(told(&t.app).is_some());
    reload(&mut t, "offline_mode = true\n");
    assert!(t.app.dialog.is_none());
}
