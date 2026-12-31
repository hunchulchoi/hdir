//! HDIR-490: the registry in the window of the plugins. The registry is a fake
//! in memory, plugins go into temporary folders, nothing is started.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::job_window::{advance, fake_mono, tick_until};
use super::*;
use crate::plugin::run::fake::Fake as Runs;
use crate::plugin::run::{Command, Runner};
use crate::plugin::testkit::{Fake, FakeWeb, members, plugin, source};
use crate::preview_hook::{Captured, Failed};
use crate::update::Ended;

struct Setup {
    _files: TempDir,
    cfg: TempDir,
    web: Arc<FakeWeb>,
    runs: Arc<Runs>,
    app: App,
}

fn setup(plugins: &[Fake]) -> Setup {
    let files = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let web = Arc::new(FakeWeb::default());
    web.serve(members(5, plugins));
    let runs = Runs::answering("row\n");
    let mut app = App::new(files.path().to_path_buf(), files.path().to_path_buf());
    app.config_dir = Some(cfg.path().to_path_buf());
    app.plugin_runner = Some(runs.clone());
    app.mono = fake_mono;
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    app.note_input();
    app.enable_plugin_registry(source(&web));
    Setup {
        _files: files,
        cfg,
        web,
        runs,
        app,
    }
}

fn settle(app: &mut App) {
    tick_until(app, "the plugin window", |a| {
        !a.plugin.as_ref().is_some_and(|p| p.busy()) && !a.plugin_repo_busy()
    });
    app.tick();
}

fn screen(app: &mut App) -> String {
    draw_text(app, 160, 40)
}

/// The window on the whole screen, everything read.
fn open(app: &mut App) {
    let _ = screen(app);
    for c in ['\\', 'x', '+'] {
        press(app, KeyCode::Char(c));
    }
    settle(app);
    press(app, KeyCode::Char('f'));
}

fn key(app: &mut App, c: char) {
    press(app, KeyCode::Char(c));
    settle(app);
}

fn wait_guard(app: &mut App) {
    advance(2000);
    app.tick();
}

fn yes(app: &mut App) {
    wait_guard(app);
    press(app, KeyCode::Char('y'));
    wait_guard(app);
    press(app, KeyCode::Enter);
    settle(app);
}

fn no(app: &mut App) {
    wait_guard(app);
    press(app, KeyCode::Enter);
    settle(app);
}

fn script(s: &Setup) -> PathBuf {
    s.cfg.path().join("plugins/a/list.sh")
}

fn line<'a>(text: &'a str, with: &str) -> &'a str {
    text.lines()
        .find(|l| l.contains(with))
        .unwrap_or_else(|| panic!("no {with:?} in\n{text}"))
}

fn install(s: &mut Setup) {
    key(&mut s.app, 'i');
    assert!(s.app.dialog.is_some(), "not asked: {}", screen(&mut s.app));
    yes(&mut s.app);
    assert!(script(s).is_file(), "{}", screen(&mut s.app));
}

#[test]
fn opening_the_window_looks_and_lists_name_status_and_version() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    let text = screen(&mut s.app);
    let row = line(&text, "Title a");
    let at = |w: &str| row.find(w).unwrap_or_else(|| panic!("{w} in {row}"));
    assert!(
        at("a ") < at("설치 안 됨") && at("설치 안 됨") < at("1.0.0"),
        "{row}"
    );
    assert!(text.contains("설명"), "what it is about: {text}");
    assert_eq!(s.web.asked().len(), 2);
}

#[test]
fn i_asks_first_and_installs_without_running_or_allowing() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    key(&mut s.app, 'i');
    let text = screen(&mut s.app);
    assert!(text.contains("내 권한으로"), "{text}");
    // a bare Enter cancels
    no(&mut s.app);
    assert!(s.app.dialog.is_none() && !script(&s).exists());
    install(&mut s);
    let text = screen(&mut s.app);
    assert!(text.contains("설치됨"), "{text}");
    assert_eq!(s.runs.count(), 0);
    assert!(!s.cfg.path().join("plugin-approvals.toml").exists());
    key(&mut s.app, 'i');
    assert!(s.app.dialog.is_none(), "it is installed");
}

#[test]
fn u_updates_and_asks_red_before_edits_are_lost() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    install(&mut s);
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'r');
    assert!(screen(&mut s.app).contains("업데이트 있음"));
    // edited after the row was shown
    fs::write(script(&s), "mine").unwrap();
    key(&mut s.app, 'u');
    let text = screen(&mut s.app);
    assert!(text.contains("list.sh") && s.app.dialog.is_some(), "{text}");
    assert!(matches!(
        &s.app.dialog,
        Some((Dialog::Choice { danger: true, .. }, _))
    ));
    no(&mut s.app);
    assert_eq!(fs::read_to_string(script(&s)).unwrap(), "mine");
    key(&mut s.app, 'u');
    yes(&mut s.app);
    assert!(fs::read_to_string(script(&s)).unwrap().contains("echo 2"));
    assert_eq!(s.runs.count(), 0);
    assert!(!s.cfg.path().join("plugin-approvals.toml").exists());
}

#[test]
fn an_update_without_edits_is_not_asked_about() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    install(&mut s);
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'u');
    assert!(s.app.dialog.is_none());
    assert!(fs::read_to_string(script(&s)).unwrap().contains("echo 2"));
}

#[test]
fn offline_asks_nothing_whatever_is_pressed_and_says_so() {
    let mut s = setup(&[plugin("a", "1")]);
    s.app.settings.offline = true;
    open(&mut s.app);
    for c in ['r', 'i', 'u'] {
        key(&mut s.app, c);
    }
    advance(3 * 24 * 60 * 60 * 1000);
    for _ in 0..20 {
        s.app.tick();
    }
    settle(&mut s.app);
    assert_eq!(s.web.asked(), Vec::<String>::new());
    let text = screen(&mut s.app);
    assert!(text.contains("오프라인 모드: 저장소를 보지 않음"), "{text}");
}

#[test]
fn check_updates_off_leaves_only_r() {
    let mut s = setup(&[plugin("a", "1")]);
    s.app.settings.plugins.check_updates = false;
    open(&mut s.app);
    s.app.tick();
    settle(&mut s.app);
    assert_eq!(s.web.asked(), Vec::<String>::new());
    key(&mut s.app, 'r');
    assert_eq!(s.web.asked().len(), 2);
}

#[test]
fn the_daily_look_needs_no_window_and_is_made_once() {
    let mut s = setup(&[plugin("a", "1")]);
    s.app.tick();
    settle(&mut s.app);
    for _ in 0..20 {
        s.app.tick();
    }
    settle(&mut s.app);
    assert_eq!(s.web.asked().len(), 2);
}

#[test]
fn a_look_that_fails_is_told_and_what_was_kept_is_shown() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    s.web.fail(Some(Ended::Code(Some(6))));
    key(&mut s.app, 'r');
    let text = screen(&mut s.app);
    assert!(
        text.contains("저장소를 볼 수 없음") && text.contains("curl 6"),
        "{text}"
    );
    assert!(
        text.contains("마지막으로 받은 때") && text.contains("Title a"),
        "{text}"
    );
}

#[test]
fn what_the_index_says_is_drawn_without_controls() {
    let mut bad = plugin("a", "1");
    bad.extra = json!({
        "title": "ti\u{1b}[31m\u{202e}tle",
        "about": {"ko": "ab\u{1b}]0;x\u{7}\u{202e}out", "en": "x"},
        "withdrawn": "wh\u{1b}[2J\u{202e}y",
        "needs": ["ne\u{1b}ed\u{2066}"],
    });
    let mut s = setup(&[bad]);
    open(&mut s.app);
    let text = screen(&mut s.app);
    assert!(text.contains("title") && text.contains("why"), "{text}");
    for c in ['\u{1b}', '\u{202e}', '\u{2066}', '\u{7}'] {
        assert!(!text.contains(c), "{c:?}: {text:?}");
    }
    key(&mut s.app, 'i');
    assert!(s.app.dialog.is_none(), "withdrawn is not installed");
}

#[test]
fn slash_searches_the_list_and_esc_clears_it() {
    let mut s = setup(&[plugin("alpha", "1"), plugin("beta", "1")]);
    open(&mut s.app);
    press(&mut s.app, KeyCode::Char('/'));
    for c in "bet".chars() {
        press(&mut s.app, KeyCode::Char(c));
    }
    let text = screen(&mut s.app);
    assert!(
        text.contains("Title beta") && !text.contains("Title alpha"),
        "{text}"
    );
    press(&mut s.app, KeyCode::Enter);
    press(&mut s.app, KeyCode::Esc);
    assert!(screen(&mut s.app).contains("Title alpha"));
    // out of the full screen, then out of the window
    press(&mut s.app, KeyCode::Esc);
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.plugin.is_none());
}

/// Its action does not end until the test says so.
struct Held(Arc<AtomicBool>);

impl Runner for Held {
    fn run(
        &self,
        command: &Command,
        _: &std::sync::atomic::AtomicBool,
    ) -> Result<Captured, Failed> {
        let action = command
            .argv
            .iter()
            .any(|a| a.to_string_lossy().ends_with("go.sh"));
        while action && !self.0.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(Captured {
            bytes: b"row\n".to_vec(),
            truncated: false,
        })
    }
}

#[test]
fn a_plugin_whose_command_runs_is_not_updated() {
    let toml = "api = 1\ntitle = \"t\"\nlist = [\"./list.sh\"]\n\
                [[actions]]\ntitle = \"go\"\nrun = [\"./go.sh\"]\nshow = \"quiet\"\n";
    let acting = |text: &str| {
        let mut p = plugin("a", text);
        p.files[0].1 = toml.into();
        p.files.push(("go.sh", "#!/bin/sh\n".into()));
        p
    };
    let mut s = setup(&[acting("1")]);
    let done = Arc::new(AtomicBool::new(false));
    s.app.plugin_runner = Some(Arc::new(Held(done.clone())));
    open(&mut s.app);
    install(&mut s);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    yes(&mut s.app);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    // the action is asked about too, once it is checked
    tick_until(&mut s.app, "the action's question", |a| a.dialog.is_some());
    yes(&mut s.app);
    tick_until(&mut s.app, "the action", |a| {
        a.plugin_acts.running_title().is_some()
    });
    press(&mut s.app, KeyCode::Char('q'));
    s.web.serve(members(6, &[acting("2")]));
    open(&mut s.app);
    let asked = s.web.asked().len();
    press(&mut s.app, KeyCode::Char('u'));
    s.app.tick();
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("도는 중"), "{said}");
    assert_eq!(s.web.asked().len(), asked, "nothing was fetched");
    assert!(fs::read_to_string(script(&s)).unwrap().contains("echo 1"));
    done.store(true, Ordering::SeqCst);
    tick_until(&mut s.app, "the action's end", |a| !a.plugin_acts.acting());
}

#[test]
fn the_f9_menu_and_the_palette_open_the_window() {
    let mut s = setup(&[]);
    s.app.open_main_menu();
    let at = s
        .app
        .menu
        .as_ref()
        .and_then(|m| m.menu.items.iter().position(|i| i.starts_with("플러그인")));
    assert!(at.is_some(), "no row in the F9 menu");
}

#[test]
fn the_palette_opens_the_window() {
    let mut s = setup(&[plugin("a", "1")]);
    let _ = screen(&mut s.app);
    let ctrl_e = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL);
    s.app.handle_key(ctrl_e);
    assert!(s.app.palette.is_some());
    for c in "플러그인".chars() {
        press(&mut s.app, KeyCode::Char(c));
    }
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.palette.is_none());
    let text = screen(&mut s.app);
    assert!(s.app.plugin.is_some() && text.contains("Title a"), "{text}");
}

/// Until the fetch has been let go and its worker has ended.
fn ended(s: &mut Setup, readers: usize) {
    let web = s.web.clone();
    tick_until(&mut s.app, "the fetch's end", |a| {
        web.waiting() == 0 && Arc::strong_count(&a.list_readers) <= readers
    });
}

fn held_look(s: &mut Setup) -> usize {
    let readers = Arc::strong_count(&s.app.list_readers);
    s.web.hold_at("index.json");
    s.app.tick();
    let web = s.web.clone();
    tick_until(&mut s.app, "the fetch", |_| web.waiting() == 1);
    readers
}

fn no_failed_look(s: &Setup) {
    let state = crate::plugin::catalog::read_state(s.cfg.path());
    assert_eq!(state, crate::plugin::catalog::State::default());
}

#[test]
fn offline_turned_on_during_a_fetch_stops_it_and_counts_nothing() {
    let mut s = setup(&[plugin("a", "1")]);
    let readers = held_look(&mut s);
    s.app.settings.offline = true;
    s.app.settle_offline();
    ended(&mut s, readers);
    no_failed_look(&s);
    assert_eq!(s.web.asked().len(), 1);
    // and off again: it looks
    s.web.release();
    s.app.settings.offline = false;
    s.app.settle_offline();
    s.app.tick();
    settle(&mut s.app);
    assert_eq!(s.web.asked().len(), 3);
}

#[test]
fn quitting_during_a_fetch_stops_it_and_counts_nothing() {
    let mut s = setup(&[plugin("a", "1")]);
    s.app.settings.confirm_quit = false;
    let readers = held_look(&mut s);
    press(&mut s.app, KeyCode::F(10));
    assert!(!s.app.running && s.web.stopped());
    ended(&mut s, readers);
    no_failed_look(&s);
}

#[test]
fn offline_turned_on_during_an_install_installs_nothing() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    s.web.hold_at("plugins/");
    press(&mut s.app, KeyCode::Char('i'));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('y'));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    let web = s.web.clone();
    tick_until(&mut s.app, "the files", |_| web.waiting() == 1);
    s.app.settings.offline = true;
    s.app.settle_offline();
    settle(&mut s.app);
    assert!(!script(&s).exists());
    assert_eq!(s.web.waiting(), 0);
}

#[test]
fn a_hdir_that_does_not_look_by_itself_asks_only_for_r() {
    let mut s = setup(&[plugin("a", "1")]);
    let mut quiet = source(&s.web);
    quiet.by_itself = false;
    s.app.enable_plugin_registry(quiet);
    open(&mut s.app);
    s.app.tick();
    settle(&mut s.app);
    assert_eq!(s.web.asked(), Vec::<String>::new());
    key(&mut s.app, 'r');
    assert_eq!(s.web.asked().len(), 2);
}

#[test]
fn an_open_plugin_is_not_written_over_by_a_late_yes() {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    install(&mut s);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    yes(&mut s.app);
    fs::write(script(&s), "mine").unwrap();
    let asked = s.web.asked().len();
    let shown = crate::plugin::catalog::Confirmed {
        name: "a".into(),
        ..Default::default()
    };
    s.app.answer_plugin_overwrite(Box::new(shown), true);
    settle(&mut s.app);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("열려 있어"), "{said}");
    assert_eq!(s.web.asked().len(), asked);
    assert_eq!(fs::read_to_string(script(&s)).unwrap(), "mine");
}

/// `d` on the row, then the question that comes from a worker.
fn ask_remove(s: &mut Setup) {
    key(&mut s.app, 'd');
    assert!(s.app.dialog.is_some(), "not asked: {}", screen(&mut s.app));
}

fn plugin_folder(s: &Setup) -> PathBuf {
    s.cfg.path().join("plugins/a")
}

fn data_folder(s: &Setup) -> PathBuf {
    s.cfg.path().join("plugin-data/a")
}

fn installed() -> Setup {
    let mut s = setup(&[plugin("a", "1")]);
    open(&mut s.app);
    install(&mut s);
    s
}

#[test]
fn d_asks_cancel_first_and_removes_in_offline_mode_too() {
    let mut s = installed();
    s.app.settings.offline = true;
    s.app.settle_offline();
    let asked = s.web.asked().len();
    ask_remove(&mut s);
    let text = screen(&mut s.app);
    assert!(
        text.contains("plugins") && text.contains("지웁니다"),
        "{text}"
    );
    assert!(!text.contains("자료까지"), "there is none: {text}");
    // a bare Enter cancels
    no(&mut s.app);
    assert!(s.app.dialog.is_none() && script(&s).is_file());
    ask_remove(&mut s);
    yes(&mut s.app);
    assert!(!plugin_folder(&s).exists(), "{}", screen(&mut s.app));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("a: 제거함"), "{said}");
    // the list was read again
    let text = screen(&mut s.app);
    assert!(text.contains("설치 안 됨"), "{text}");
    assert_eq!(s.web.asked().len(), asked, "nothing was asked for");
    key(&mut s.app, 'd');
    assert!(s.app.dialog.is_none(), "it is not installed");
}

#[test]
fn the_question_names_the_data_and_has_a_button_for_it() {
    for with_data in [false, true] {
        let mut s = installed();
        fs::create_dir_all(data_folder(&s)).unwrap();
        ask_remove(&mut s);
        let text = screen(&mut s.app);
        assert!(text.contains("plugin-data"), "{text}");
        assert!(text.contains("자료까지"), "{text}");
        wait_guard(&mut s.app);
        press(&mut s.app, KeyCode::Char('y'));
        if with_data {
            press(&mut s.app, KeyCode::Right);
        }
        wait_guard(&mut s.app);
        press(&mut s.app, KeyCode::Enter);
        settle(&mut s.app);
        if with_data {
            // nothing brings it back: asked once more, and nothing done yet
            assert!(plugin_folder(&s).is_dir() && data_folder(&s).is_dir());
            let text = screen(&mut s.app);
            assert!(text.contains("되돌릴 수 없음"), "{text}");
            assert!(text.contains("plugin-data"), "{text}");
            yes(&mut s.app);
        }
        assert!(!plugin_folder(&s).exists());
        assert_eq!(data_folder(&s).is_dir(), !with_data);
    }
}

#[test]
fn a_bare_enter_at_the_question_for_the_data_removes_nothing() {
    let mut s = installed();
    fs::create_dir_all(data_folder(&s)).unwrap();
    ask_remove(&mut s);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Left);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    no(&mut s.app);
    assert!(s.app.dialog.is_none());
    assert!(plugin_folder(&s).is_dir() && data_folder(&s).is_dir());
}

#[test]
fn an_edited_one_is_said_to_be_kept_and_is() {
    let mut s = installed();
    fs::write(script(&s), "mine").unwrap();
    ask_remove(&mut s);
    let text = screen(&mut s.app);
    assert!(text.contains("지우지 않고"), "{text}");
    yes(&mut s.app);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("removed-a-"), "{said}");
    assert!(!plugin_folder(&s).exists());
    let staged = fs::read_dir(s.cfg.path().join("plugin-staging")).unwrap();
    let mut kept = staged.map(|e| e.unwrap().path().join("a/list.sh"));
    assert!(kept.any(|p| fs::read_to_string(p).is_ok_and(|t| t == "mine")));
}

#[test]
fn a_broken_plugin_is_removed_too() {
    let mut s = setup(&[]);
    fs::create_dir_all(plugin_folder(&s)).unwrap();
    fs::write(plugin_folder(&s).join("plugin.toml"), "not [toml").unwrap();
    open(&mut s.app);
    ask_remove(&mut s);
    yes(&mut s.app);
    assert!(!plugin_folder(&s).exists(), "{}", screen(&mut s.app));
}

/// The first press only ends the search of the list.
#[test]
fn f8_and_delete_ask_nothing_while_the_list_is_searched() {
    for key in [KeyCode::F(8), KeyCode::Delete] {
        let mut s = installed();
        press(&mut s.app, KeyCode::Char('/'));
        // (the question comes from a thread: both presses are waited for)
        press(&mut s.app, key);
        settle(&mut s.app);
        assert!(s.app.dialog.is_none() && script(&s).is_file(), "{key}");
        assert!(!s.app.plugin.as_ref().unwrap().typing(), "{key}");
        press(&mut s.app, key);
        settle(&mut s.app);
        assert!(s.app.dialog.is_some(), "the second press asks: {key}");
    }
}

#[test]
fn removing_is_dim_for_a_plugin_that_is_not_there() {
    use crate::leader::Cmd;
    let why = |a: &App, c| a.why_not_cmd(Context::Plugin, c);
    let mut s = setup(&[plugin("alpha", "1")]);
    open(&mut s.app);
    for cmd in [Cmd::Letter('d'), Cmd::Key(8)] {
        let said = why(&s.app, cmd).unwrap_or_default();
        assert!(said.contains("설치되어 있지 않음"), "{cmd:?}: {said}");
    }
    let s = installed();
    for cmd in [Cmd::Letter('d'), Cmd::Key(8)] {
        assert_eq!(why(&s.app, cmd), None, "{cmd:?}");
    }
}

#[test]
fn d_is_refused_while_the_registry_is_at_work() {
    let mut s = installed();
    s.web.hold_at("index.json");
    press(&mut s.app, KeyCode::Char('r'));
    let web = s.web.clone();
    tick_until(&mut s.app, "the fetch", |_| web.waiting() == 1);
    for key in [KeyCode::Char('d'), KeyCode::F(8), KeyCode::Delete] {
        s.app.status = None;
        press(&mut s.app, key);
        assert_eq!(
            s.app.status.as_deref(),
            Some("플러그인 저장소 작업이 진행 중"),
            "{key}"
        );
        assert!(s.app.dialog.is_none() && script(&s).is_file());
    }
    s.web.release();
    settle(&mut s.app);
}

#[test]
fn a_plugin_opened_under_the_question_is_not_removed() {
    let mut s = installed();
    ask_remove(&mut s);
    // as the palette does, past the question
    let dir = plugin_folder(&s);
    s.app.plugin.as_mut().unwrap().show(dir.clone());
    tick_until(&mut s.app, "the table", |a| {
        a.plugin.as_ref().is_some_and(|p| p.opened(&dir))
    });
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('y'));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    // (read before the plugin's own question comes over it)
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("열려 있어"), "{said}");
    settle(&mut s.app);
    assert!(script(&s).is_file());
}

#[test]
fn a_plugin_whose_command_runs_is_not_removed() {
    let toml = "api = 1\ntitle = \"t\"\nlist = [\"./list.sh\"]\n\
                [[actions]]\ntitle = \"go\"\nrun = [\"./go.sh\"]\nshow = \"quiet\"\n";
    let mut p = plugin("a", "1");
    p.files[0].1 = toml.into();
    p.files.push(("go.sh", "#!/bin/sh\n".into()));
    let mut s = setup(&[p]);
    let done = Arc::new(AtomicBool::new(false));
    s.app.plugin_runner = Some(Arc::new(Held(done.clone())));
    open(&mut s.app);
    install(&mut s);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    yes(&mut s.app);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    tick_until(&mut s.app, "the action's question", |a| a.dialog.is_some());
    yes(&mut s.app);
    tick_until(&mut s.app, "the action", |a| {
        a.plugin_acts.running_title().is_some()
    });
    press(&mut s.app, KeyCode::Char('q'));
    open(&mut s.app);
    press(&mut s.app, KeyCode::Char('d'));
    s.app.tick();
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("도는 중"), "{said}");
    assert!(s.app.dialog.is_none() && script(&s).is_file());
    done.store(true, Ordering::SeqCst);
    tick_until(&mut s.app, "the action's end", |a| !a.plugin_acts.acting());
}

#[test]
fn the_hint_and_f1_name_the_key() {
    let mut s = installed();
    let text = screen(&mut s.app);
    assert!(text.contains("d 제거"), "{text}");
    press(&mut s.app, KeyCode::F(1));
    let mut all = String::new();
    for _ in 0..40 {
        all += &screen(&mut s.app);
        press(&mut s.app, KeyCode::PageDown);
    }
    assert!(all.contains("플러그인 제거"), "{all}");
}

#[test]
fn u_and_d_leave_a_plugin_that_another_hdir_uses() {
    let mut s = installed();
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'r');
    let elsewhere = crate::plugin::install::using(s.cfg.path(), "a").unwrap();
    let before = fs::read_to_string(script(&s)).unwrap();
    for letter in ['u', 'd'] {
        s.app.status = None;
        s.app.fail_box.clear();
        key(&mut s.app, letter);
        let said = s.app.status.clone().unwrap_or_default();
        assert!(said.contains("다른 hdir에서 쓰는 중"), "{letter}: {said}");
        assert!(s.app.dialog.is_none(), "{letter}: asked all the same");
    }
    assert_eq!(fs::read_to_string(script(&s)).unwrap(), before);
    drop(elsewhere);
}

#[test]
fn an_edited_plugin_that_another_hdir_uses_is_not_asked_about() {
    let mut s = installed();
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'r');
    fs::write(script(&s), "mine").unwrap();
    let elsewhere = crate::plugin::install::using(s.cfg.path(), "a").unwrap();
    key(&mut s.app, 'u');
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("다른 hdir에서 쓰는 중"), "{said}");
    assert!(s.app.dialog.is_none(), "asked all the same");
    drop(elsewhere);
    s.app.fail_box.clear();
    key(&mut s.app, 'u');
    assert!(s.app.dialog.is_some(), "not asked");
}

fn records_file(s: &Setup) -> PathBuf {
    s.cfg.path().join("plugin-installs.toml")
}

fn note_file(s: &Setup) -> PathBuf {
    s.cfg.path().join("plugin-staging/a.new.toml")
}

/// What a kill between the first install and its record leaves.
fn killed_first_install(s: &Setup) {
    fs::rename(records_file(s), note_file(s)).unwrap();
}

/// What a kill between the swap of an update and its record leaves.
fn killed_update(s: &mut Setup) {
    let old = fs::read(records_file(s)).unwrap();
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'r');
    key(&mut s.app, 'u');
    fs::rename(records_file(s), note_file(s)).unwrap();
    fs::write(records_file(s), old).unwrap();
}

fn reopen(s: &mut Setup) {
    key(&mut s.app, 'q');
    assert!(s.app.plugin.is_none());
    open(&mut s.app);
}

fn deleted_by_d(s: &mut Setup) {
    ask_remove(s);
    let text = screen(&mut s.app);
    assert!(text.contains("지웁니다"), "{text}");
    yes(&mut s.app);
    assert!(!plugin_folder(s).exists(), "{}", screen(&mut s.app));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(!said.contains("removed-a-"), "{said}");
}

#[test]
fn the_window_mends_what_a_kill_left_before_it_compares() {
    for update in [false, true] {
        let mut s = installed();
        match update {
            true => killed_update(&mut s),
            false => killed_first_install(&s),
        }
        reopen(&mut s);
        let text = screen(&mut s.app);
        let row = line(&text, "│ a ");
        assert!(row.contains("설치됨"), "{update}: {row}");
        assert!(!note_file(&s).exists());
        deleted_by_d(&mut s);
    }
}

/// The kill came while the window was open: the list is not read again first.
#[test]
fn d_and_u_mend_before_they_look() {
    let mut s = installed();
    killed_update(&mut s);
    key(&mut s.app, 'u');
    assert!(s.app.dialog.is_none(), "{}", screen(&mut s.app));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("이미 최신"), "{said}");

    let mut s = installed();
    killed_first_install(&s);
    deleted_by_d(&mut s);
}

#[test]
fn a_removal_mends_after_the_yes_too() {
    let mut s = installed();
    ask_remove(&mut s);
    killed_first_install(&s);
    yes(&mut s.app);
    assert!(!plugin_folder(&s).exists(), "{}", screen(&mut s.app));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(!said.contains("removed-a-"), "{said}");
    assert!(!note_file(&s).exists());
}

#[test]
fn what_mending_has_to_say_is_shown() {
    let mut s = installed();
    let old = s.cfg.path().join("plugin-staging/a.old");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("list.sh"), "my edit").unwrap();
    reopen(&mut s);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("edited-a-"), "{said}");
}

#[test]
fn a_lock_that_another_hdir_holds_does_not_keep_the_list_away() {
    let mut s = installed();
    killed_first_install(&s);
    let lock = fs::File::open(s.cfg.path().join("plugin-staging/.lock")).unwrap();
    lock.try_lock().unwrap();
    reopen(&mut s);
    let text = screen(&mut s.app);
    assert!(line(&text, "│ a ").contains("직접 넣음"), "{text}");
    assert!(note_file(&s).is_file());
}

#[test]
fn the_red_question_says_when_not_every_file_was_looked_at() {
    let mut s = installed();
    for i in 0..210 {
        fs::write(plugin_folder(&s).join(format!("x{i:03}")), "x").unwrap();
    }
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'r');
    key(&mut s.app, 'u');
    let text = screen(&mut s.app);
    assert!(text.contains("더 있음"), "{text}");
}

#[test]
fn root_in_a_users_folder_sees_the_list_and_is_told_at_i() {
    let mut s = setup(&[plugin("a", "1")]);
    let _root = crate::plugin::root::pretend(s.cfg.path());
    open(&mut s.app);
    assert!(line(&screen(&mut s.app), "Title a").contains("설치 안 됨"));
    let asked = s.web.asked().len();
    key(&mut s.app, 'i');
    assert!(s.app.dialog.is_none(), "asked all the same");
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("sudo 없이"), "{said}");
    assert_eq!(s.web.asked().len(), asked);
    assert!(!s.cfg.path().join("plugin-cache").exists());
    assert!(!s.cfg.path().join("plugin-staging").exists());
}

#[test]
fn root_in_a_users_folder_opens_a_plugin_and_updates_or_removes_none() {
    let mut s = installed();
    s.web.serve(members(6, &[plugin("a", "2")]));
    key(&mut s.app, 'r');
    fs::remove_dir_all(s.cfg.path().join("plugin-staging")).unwrap();
    let before = fs::read(records_file(&s)).unwrap();
    let _root = crate::plugin::root::pretend(s.cfg.path());
    let asked = s.web.asked().len();
    for letter in ['u', 'd'] {
        s.app.status = None;
        s.app.fail_box.clear();
        key(&mut s.app, letter);
        assert!(s.app.dialog.is_none(), "{letter}");
        let said = s.app.status.clone().unwrap_or_default();
        assert!(said.contains("sudo 없이"), "{letter}: {said}");
    }
    assert_eq!(s.web.asked().len(), asked);
    assert_eq!(fs::read(records_file(&s)).unwrap(), before);
    // as ever, asked first
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_some(), "not opened");
    yes(&mut s.app);
    assert_eq!(s.runs.count(), 1);
    assert!(!s.cfg.path().join("plugin-staging").exists());
}

#[test]
fn root_in_a_users_folder_does_not_look_every_day() {
    for root in [false, true] {
        let mut s = setup(&[plugin("a", "1")]);
        let _root = root.then(|| crate::plugin::root::pretend(s.cfg.path()));
        s.app.tick();
        settle(&mut s.app);
        assert_eq!(s.web.asked().is_empty(), root, "{:?}", s.web.asked());
    }
}
