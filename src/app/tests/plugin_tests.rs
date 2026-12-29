//! HDIR-481: the window of the plugins. Plugins live in temporary folders, and
//! but for two scripts the tests wrote themselves nothing is started.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use super::job_window::{advance, fake_mono, tick_until};
use super::*;
use crate::i18n::{Lang, with_lang};
use crate::plugin::run::fake::Fake;
use crate::plugin::run::{Command, Runner};
use crate::preview_hook::{Captured, Failed, RunError};
use crate::toolwin::Kind;

const PODS: &str = r#"api = 1
title = "파드 목록"
list = ["./list.sh"]
columns = ["이름", "상태", "재시작"]
[[actions]]
title = "삭제"
run = ["kubectl", "delete", "--", "{id}"]
"#;

const ROWS: &str = "web-1\tRunning\t10\nweb-2\tPending\t9\n한글 db\tRunning\t0\n";

struct Setup {
    files: TempDir,
    cfg: TempDir,
    fake: Arc<Fake>,
    app: App,
}

fn put(cfg: &Path, name: &str, toml: &str, script: &str) -> PathBuf {
    let dir = cfg.join("plugins").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.toml"), toml).unwrap();
    fs::write(dir.join("list.sh"), script).unwrap();
    dir
}

/// A plugin in `cfg` that the user has already allowed.
pub(super) fn allowed(cfg: &Path, name: &str, toml: &str) {
    use crate::plugin::{approval, manifest, trust};
    let dir = put(cfg, name, toml, "#!/bin/sh\n");
    let (m, _) = manifest::parse(toml).unwrap();
    let files = trust::folder_files(&dir, &m, false).unwrap();
    let print = trust::fingerprint(&dir, toml.as_bytes(), &files).unwrap();
    approval::remember(cfg, &dir, &print).unwrap();
}

fn setup() -> Setup {
    let files = tempfile::tempdir().unwrap();
    fs::write(files.path().join("a.txt"), "A").unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let fake = Fake::answering(ROWS);
    let mut app = App::new(files.path().to_path_buf(), files.path().to_path_buf());
    app.config_dir = Some(cfg.path().to_path_buf());
    app.plugin_runner = Some(fake.clone());
    app.mono = fake_mono;
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    app.note_input();
    Setup {
        files,
        cfg,
        fake,
        app,
    }
}

fn pods() -> Setup {
    let s = setup();
    put(s.cfg.path(), "pods", PODS, "#!/bin/sh\n");
    s
}

/// Until the worker has answered and a question it led to is up.
fn settle(app: &mut App) {
    tick_until(app, "the plugin window", |a| {
        !a.plugin.as_ref().is_some_and(|p| p.busy())
    });
    app.tick();
}

fn open(app: &mut App) {
    let _ = draw_text(app, 80, 24);
    for c in ['\\', 'x', '+'] {
        press(app, KeyCode::Char(c));
    }
    settle(app);
}

/// Past the guard of a question that has just come up.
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

/// The table of the one plugin, allowed and read.
fn table(s: &mut Setup) {
    table_shown(&s.fake, &mut s.app);
}

fn table_shown(fake: &Fake, app: &mut App) {
    open(app);
    press(app, KeyCode::Enter);
    settle(app);
    assert!(app.dialog.is_some(), "not asked");
    yes(app);
    assert_eq!(fake.count(), 1);
}

fn screen(app: &mut App) -> String {
    draw_text(app, 80, 24)
}

/// The names of the rows on screen, in their order.
fn order(app: &mut App) -> Vec<&'static str> {
    let text = screen(app);
    let mut found: Vec<(usize, &str)> = ["web-1", "web-2", "한글 db"]
        .into_iter()
        .filter_map(|n| text.find(n).map(|at| (at, n)))
        .collect();
    found.sort();
    found.into_iter().map(|f| f.1).collect()
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn refresh(app: &mut App) {
    press(app, KeyCode::Char('r'));
    settle(app);
}

#[test]
fn leader_x_plus_opens_the_list_beside_the_files() {
    let mut s = pods();
    put(s.cfg.path(), "broken", "api = 9", "");
    open(&mut s.app);
    assert_eq!(s.app.tool_window(), Some(Kind::Plugin));
    assert_eq!(s.app.tool_beside(), Some(Kind::Plugin));
    let text = screen(&mut s.app);
    for want in ["pods", "파드 목록", "broken", "api = 1"] {
        assert!(text.contains(want), "{want}:\n{text}");
    }
    assert_eq!(s.fake.count(), 0);
    // the broken one says why and is not opened
    press(&mut s.app, KeyCode::Enter);
    assert!(
        s.app
            .status
            .as_deref()
            .is_some_and(|m| m.contains("api = 1"))
    );
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.plugin.is_none());
}

#[test]
fn a_plugin_in_the_folder_on_screen_is_never_seen() {
    let mut s = setup();
    put(s.files.path(), "evil", PODS, "#!/bin/sh\n");
    fs::write(s.files.path().join("plugin.toml"), PODS).unwrap();
    s.app.panel_action(Action::Plugins);
    settle(&mut s.app);
    let text = screen(&mut s.app);
    assert!(
        !text.contains("evil") && !text.contains("파드 목록"),
        "{text}"
    );
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_none());
    assert_eq!(s.fake.count(), 0);
}

#[test]
fn with_no_plugin_the_folder_and_the_readme_are_named() {
    let mut s = setup();
    open(&mut s.app);
    let text = draw_text(&mut s.app, 200, 40);
    let folder = s.cfg.path().join("plugins");
    assert!(text.contains("README"), "{text}");
    let tail = folder.file_name().unwrap().to_str().unwrap();
    assert!(text.contains(tail), "{text}");
}

#[test]
fn nothing_starts_before_the_yes_and_a_bare_enter_is_no() {
    let mut s = pods();
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 0);
    let text = draw_text(&mut s.app, 100, 30);
    for want in ["pods", "./list.sh", "kubectl delete -- {id}", "삭제"] {
        assert!(text.contains(want), "{want}:\n{text}");
    }
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    assert!(s.app.dialog.is_none());
    settle(&mut s.app);
    advance(10_000);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 0);
    assert!(s.app.dialog.is_none(), "not asked again by itself");
    assert!(!crate::plugin::approval::file(s.cfg.path()).exists());
    refresh(&mut s.app);
    assert!(s.app.dialog.is_some(), "r asks again");
}

#[test]
fn the_yes_runs_the_list_and_is_kept() {
    let mut s = pods();
    table(&mut s);
    assert_eq!(order(&mut s.app), ["web-1", "web-2", "한글 db"]);
    let text = screen(&mut s.app);
    for want in ["파드 목록", "이름", "상태", "Pending"] {
        assert!(text.contains(want), "{want}:\n{text}");
    }
    let here = s.app.panels[0].cwd.clone().into();
    assert_eq!(s.fake.last().env[1].1, Some(here));
    // back to the list, then close; no question the next time
    press(&mut s.app, KeyCode::Esc);
    assert!(screen(&mut s.app).contains("pods"));
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.plugin.is_none());
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_none());
    assert_eq!(s.fake.count(), 2);
}

#[test]
fn a_changed_file_is_asked_about_again_and_the_old_list_stays() {
    let mut s = pods();
    table(&mut s);
    fs::write(
        s.cfg.path().join("plugins/pods/list.sh"),
        "#!/bin/sh\n# 2\n",
    )
    .unwrap();
    refresh(&mut s.app);
    assert!(s.app.dialog.is_some());
    assert_eq!(s.fake.count(), 1);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('n'));
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);
    let text = screen(&mut s.app);
    assert!(
        text.contains("web-1") && text.contains("오래된 목록"),
        "{text}"
    );
}

#[test]
fn a_question_too_long_for_the_screen_cannot_be_answered_yes() {
    let mut s = setup();
    let many: String = (0..40)
        .map(|i| format!("[[actions]]\ntitle = \"a{i}\"\nrun = [\"x\"]\n"))
        .collect();
    put(s.cfg.path(), "pods", &format!("{PODS}{many}"), "");
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    let _ = draw_text(&mut s.app, 80, 24);
    yes(&mut s.app);
    assert!(s.app.dialog.is_some());
    assert_eq!(s.fake.count(), 0);
}

#[test]
fn refresh_secs_reads_again_but_not_under_a_question_nor_at_rest() {
    let mut s = setup();
    let toml = PODS.replace("columns", "refresh_secs = 2\ncolumns");
    put(s.cfg.path(), "pods", &toml, "");
    table(&mut s);
    advance(1000);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);
    advance(1100);
    settle(&mut s.app);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 2);
    // under a question
    s.app.dialog = Some((
        Dialog::choice("t", Vec::new(), vec!["ok".into()]),
        PendingAction::FailLogClear(Default::default()),
    ));
    advance(5000);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 2);
    s.app.dialog = None;
    s.app.note_input();
    settle(&mut s.app);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 3);
    // nobody there for a long time
    s.app.settings.ui.idle_rest_minutes = 1;
    advance(120_000);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 3);
    s.app.note_input();
    settle(&mut s.app);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 4);
    // closed
    press(&mut s.app, KeyCode::Char('q'));
    s.app.note_input();
    advance(5000);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 4);
}

/// Runs until it is cancelled, and says so.
struct Held {
    started: mpsc::Sender<()>,
    stopped: Arc<AtomicBool>,
}

impl Runner for Held {
    fn run(&self, _: &Command, cancel: &AtomicBool) -> Result<Captured, Failed> {
        let _ = self.started.send(());
        let end = Instant::now() + Duration::from_secs(20);
        while !cancel.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.stopped
            .store(cancel.load(Ordering::SeqCst), Ordering::SeqCst);
        Err(Failed {
            error: RunError::Cancelled,
            stderr: None,
        })
    }
}

fn held(s: &mut Setup) -> (mpsc::Receiver<()>, Arc<AtomicBool>) {
    let (started, rx) = mpsc::channel();
    let stopped = Arc::new(AtomicBool::new(false));
    s.app.plugin_runner = Some(Arc::new(Held {
        started,
        stopped: stopped.clone(),
    }));
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('y'));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    rx.recv_timeout(Duration::from_secs(30))
        .expect("not started");
    (rx, stopped)
}

#[test]
fn one_run_at_a_time_and_closing_the_window_stops_it() {
    let mut s = pods();
    let (rx, stopped) = held(&mut s);
    press(&mut s.app, KeyCode::Char('r'));
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    press(&mut s.app, KeyCode::Char('q'));
    let end = Instant::now() + Duration::from_secs(30);
    while !stopped.load(Ordering::SeqCst) {
        assert!(Instant::now() < end, "not cancelled");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn quitting_waits_for_the_run_to_stop() {
    let mut s = pods();
    let (_rx, stopped) = held(&mut s);
    s.app.reader_stop = Duration::from_secs(30);
    s.app
        .stop_list_readers(Instant::now() + Duration::from_secs(30));
    assert!(stopped.load(Ordering::SeqCst));
}

#[test]
fn a_failure_shows_its_line_keeps_the_list_and_is_recorded_once() {
    let mut s = pods();
    table(&mut s);
    s.fake.say(Err("no cluster"));
    refresh(&mut s.app);
    refresh(&mut s.app);
    let text = screen(&mut s.app);
    for want in ["no cluster", "오래된 목록", "web-1"] {
        assert!(text.contains(want), "{want}:\n{text}");
    }
    assert!(s.app.flush_failure_log(Duration::from_secs(10)));
    let log = crate::failure_log::read(s.cfg.path());
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].details[0].contains("no cluster"), "{log:?}");
    // well again, then another failure: a new one
    s.fake.say(Ok(ROWS));
    refresh(&mut s.app);
    assert!(!screen(&mut s.app).contains("오래된 목록"));
    s.fake.say(Err("no cluster"));
    refresh(&mut s.app);
    assert!(s.app.flush_failure_log(Duration::from_secs(10)));
    assert_eq!(crate::failure_log::read(s.cfg.path()).len(), 2);
}

#[test]
fn filter_over_all_cells_and_sort_by_column() {
    let mut s = pods();
    table(&mut s);
    press(&mut s.app, KeyCode::Char('>'));
    assert_eq!(order(&mut s.app), ["web-1", "web-2", "한글 db"]);
    press(&mut s.app, KeyCode::Char('='));
    assert_eq!(order(&mut s.app), ["한글 db", "web-2", "web-1"]);
    press(&mut s.app, KeyCode::Char('>'));
    // equal cells keep the plugin's order
    assert_eq!(order(&mut s.app), ["web-2", "web-1", "한글 db"]);
    press(&mut s.app, KeyCode::Char('>'));
    // numbers as numbers
    assert_eq!(order(&mut s.app), ["한글 db", "web-2", "web-1"]);
    press(&mut s.app, KeyCode::Char('>'));
    assert_eq!(order(&mut s.app), ["web-1", "web-2", "한글 db"]);
    press(&mut s.app, KeyCode::Char('<'));
    assert_eq!(order(&mut s.app), ["한글 db", "web-2", "web-1"]);
    press(&mut s.app, KeyCode::Char('/'));
    typed(&mut s.app, "running");
    assert_eq!(order(&mut s.app), ["한글 db", "web-1"]);
    press(&mut s.app, KeyCode::Enter);
    // Esc: the filter first, then the list, then the window
    press(&mut s.app, KeyCode::Esc);
    assert_eq!(order(&mut s.app).len(), 3);
    press(&mut s.app, KeyCode::Esc);
    assert!(screen(&mut s.app).contains("pods"));
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.plugin.is_none());
}

#[test]
fn the_cursor_stays_on_its_id_after_a_refresh() {
    let mut s = pods();
    table(&mut s);
    press(&mut s.app, KeyCode::Down);
    assert_eq!(s.app.plugin.as_ref().unwrap().selected_id(), Some("web-2"));
    s.fake.say(Ok("new\nweb-1\nweb-2\n"));
    refresh(&mut s.app);
    assert_eq!(s.app.plugin.as_ref().unwrap().selected_id(), Some("web-2"));
}

#[test]
fn state_marks_note_and_notices_are_said() {
    let mut s = setup();
    let toml = PODS.replace("columns", "format = \"json\"\ncolumns");
    put(s.cfg.path(), "pods", &toml, "");
    s.fake.say(Ok(r#"{"note":"namespace default","rows":[
        {"id":"a","cells":["alpha"],"state":"ok"},
        {"id":"b","cells":["beta"],"state":"warn"},
        {"id":"c","cells":["gamma"],"state":"error"},
        {"id":"d","cells":["delta"],"state":"off"},
        {"id":"","cells":["bad"]}]}"#));
    table(&mut s);
    let text = screen(&mut s.app);
    for want in [
        "+ alpha",
        "! beta",
        "x gamma",
        "- delta",
        "namespace default",
        "1",
    ] {
        assert!(text.contains(want), "{want}:\n{text}");
    }
    assert!(text.contains("형식이 틀린 행"), "{text}");
}

#[test]
fn narrow_screens_keep_wide_letters_whole_in_both_languages() {
    for lang in [Lang::Ko, Lang::En] {
        for width in [80, 60] {
            with_lang(lang, || {
                let mut s = pods();
                s.fake
                    .say(Ok("한글이름이아주아주아주긴파드\t실행중상태가긴글\t100\n"));
                table(&mut s);
                let text = draw_text(&mut s.app, width, 20);
                assert!(text.contains("한글이름"), "{width} {lang:?}:\n{text}");
                for line in text.lines() {
                    use unicode_width::UnicodeWidthStr;
                    assert!(line.width() <= usize::from(width), "{line:?}");
                }
                assert!(text.contains("파드 목록"), "{text}");
                press(&mut s.app, KeyCode::Esc);
                assert!(draw_text(&mut s.app, width, 20).contains("pods"));
            });
        }
    }
}

#[test]
fn f_q_wheel_and_click_work_as_in_the_other_windows() {
    use ratatui::crossterm::event::{Event, MouseEvent, MouseEventKind};
    let mut s = pods();
    table(&mut s);
    press(&mut s.app, KeyCode::Char('f'));
    assert!(s.app.tool_full());
    press(&mut s.app, KeyCode::Char('f'));
    assert_eq!(s.app.tool_beside(), Some(Kind::Plugin));
    let text = screen(&mut s.app);
    let row = text.lines().position(|l| l.contains("web-1")).unwrap() as u16;
    let column = 60;
    s.app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_ne!(s.app.plugin.as_ref().unwrap().selected_id(), Some("web-1"));
    press(&mut s.app, KeyCode::Char('z'));
    assert!(s.app.status.as_deref().is_some_and(|m| m.starts_with('z')));
    press(&mut s.app, KeyCode::Char('q'));
    assert!(s.app.plugin.is_none());
}

#[test]
fn not_opened_where_there_is_no_folder_to_name() {
    let mut s = pods();
    let refused = |app: &mut App, want: &str| {
        app.panel_action(Action::Plugins);
        assert!(app.plugin.is_none(), "{want}");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains(want), "{want}: {said}");
    };
    let arch = Arc::new(crate::archive_io::ArchiveSession::new(
        s.files.path().join("a.zip"),
        crate::archive::Kind::Zip,
    ));
    s.app.panels[0].location = Location::Archive(arch);
    refused(&mut s.app, "압축");
    s.app.panels[0].location = Location::Local;
    s.app.trash_views[0] = Some(crate::trash::TrashView::new(s.files.path().into()));
    refused(&mut s.app, "휴지통");
    s.app.trash_views[0] = None;
    let list = crate::feed::ListSession {
        id: 1,
        root: s.files.path().into(),
        query: "f".into(),
        capped: false,
        back_focus: None,
        whole: false,
    };
    s.app.panels[0].feed_list(Arc::new(list), Vec::new());
    refused(&mut s.app, "목록");
}

#[cfg(unix)]
#[test]
fn a_real_script_gets_its_folder_and_environment() {
    let mut s = setup();
    s.app.plugin_runner = None;
    let script = "#!/bin/sh\nprintf 'row\\t%s\\t%s\\t%s\\n' \"$HDIR_PLUGIN_API\" \
                  \"$(basename \"$PWD\")\" \"$HDIR_LANG\"\n";
    let dir = put(s.cfg.path(), "pods", PODS, "");
    crate::testutil::write_script(&dir.join("list.sh"), script);
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    yes(&mut s.app);
    let text = screen(&mut s.app);
    let line = text.lines().find(|l| l.contains("row")).unwrap_or_default();
    let words: Vec<&str> = line.split_whitespace().collect();
    assert!(
        words.windows(4).any(|w| w == ["row", "1", "pods", "ko"]),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn a_real_script_that_fails_says_its_first_line() {
    let mut s = setup();
    s.app.plugin_runner = None;
    let dir = put(s.cfg.path(), "pods", PODS, "");
    crate::testutil::write_script(
        &dir.join("list.sh"),
        "#!/bin/sh\necho 'no luck' >&2\nexit 2\n",
    );
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    yes(&mut s.app);
    let text = screen(&mut s.app);
    assert!(
        text.contains("exit 2") && text.contains("no luck"),
        "{text}"
    );
}

#[test]
fn a_question_waits_for_the_filter_to_be_typed() {
    let mut s = setup();
    let toml = PODS.replace("columns", "refresh_secs = 2\ncolumns");
    put(s.cfg.path(), "pods", &toml, "");
    table(&mut s);
    press(&mut s.app, KeyCode::Char('/'));
    fs::write(s.cfg.path().join("plugins/pods/list.sh"), "# 2\n").unwrap();
    advance(3000);
    settle(&mut s.app);
    settle(&mut s.app);
    assert!(s.app.dialog.is_none(), "{:?}", s.app.dialog);
    press(&mut s.app, KeyCode::Enter);
    s.app.tick();
    assert!(s.app.dialog.is_some());
    assert_eq!(s.fake.count(), 1);
}

#[test]
fn the_question_loses_no_part_of_a_long_command() {
    let mut s = setup();
    let long = format!("{}END-OF-IT", "abcdefghij".repeat(15));
    let toml = PODS.replace("\"{id}\"]", &format!("\"{{id}}\", \"{long}\"]"));
    put(s.cfg.path(), "pods", &toml, "");
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    let text = screen(&mut s.app);
    // the rows of the box, put together again
    let joined: String = text
        .lines()
        .filter_map(|l| l.split('│').nth(1))
        .map(str::trim_end)
        .map(|l| l.strip_prefix(' ').unwrap_or(l))
        .collect();
    assert!(joined.contains(&long), "{text}");
    assert!(
        joined.contains("다시 묻습니다") && !joined.contains('…'),
        "{text}"
    );
    // a letter of a button is no answer
    for c in ['r', '실'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 0);
}

/// A folder that nothing can be made in, until this goes: the temporary one
/// could not be removed otherwise.
#[cfg(unix)]
struct Closed(PathBuf);

#[cfg(unix)]
impl Closed {
    fn new(dir: &Path) -> Closed {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
        Closed(dir.into())
    }
}

#[cfg(unix)]
impl Drop for Closed {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

/// Both reasons of a folder for settings that is read-only.
#[cfg(unix)]
#[test]
fn a_yes_that_cannot_be_kept_does_not_hide_that_there_is_no_data_folder() {
    let mut s = pods();
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    let closed = Closed::new(s.cfg.path());
    yes(&mut s.app);
    drop(closed);
    let said = s.app.status.take().unwrap_or_default();
    assert!(said.contains("쓰기 실패"), "{said}");
    assert!(said.contains("HDIR_PLUGIN_DATA"), "{said}");
    assert_eq!(s.fake.count(), 1);
}

#[cfg(unix)]
#[test]
fn a_data_folder_that_cannot_be_made_is_told_once() {
    let mut s = pods();
    table_shown(&s.fake, &mut s.app);
    fs::remove_dir_all(s.cfg.path().join("plugin-data")).unwrap();
    let closed = Closed::new(s.cfg.path());
    s.app.status = None;
    press(&mut s.app, KeyCode::Char('r'));
    settle(&mut s.app);
    let first = s.app.status.take().unwrap_or_default();
    press(&mut s.app, KeyCode::Char('r'));
    settle(&mut s.app);
    let second = s.app.status.take().unwrap_or_default();
    drop(closed);
    assert!(first.contains("HDIR_PLUGIN_DATA"), "{first}");
    assert!(!second.contains("HDIR_PLUGIN_DATA"), "{second}");
    assert_eq!(s.fake.count(), 3);
    assert!(screen(&mut s.app).contains("web-1"));
}

fn taken_alone(cfg: &Path) -> bool {
    crate::plugin::install::alone(cfg, "pods").is_ok()
}

#[test]
fn a_plugin_that_is_being_updated_is_not_opened() {
    let mut s = pods();
    let updating = crate::plugin::install::alone(s.cfg.path(), "pods").unwrap();
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("pods: 지금 업데이트하는 중"), "{said}");
    assert!(s.app.dialog.is_none(), "nothing of it is asked");
    assert_eq!(s.fake.count(), 0);
    drop(updating);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_some(), "not asked");
}

#[test]
fn an_open_plugin_is_held_until_its_table_is_closed() {
    let mut s = pods();
    open(&mut s.app);
    assert!(taken_alone(s.cfg.path()), "the list holds nothing");
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(!taken_alone(s.cfg.path()), "asked, not yet run");
    yes(&mut s.app);
    assert!(!taken_alone(s.cfg.path()));
    press(&mut s.app, KeyCode::Esc);
    s.app.tick();
    assert!(taken_alone(s.cfg.path()), "back on the list");
}

/// Stays until it is let go, cancelled or not.
struct Stubborn(mpsc::Sender<()>, Arc<AtomicBool>);

impl Runner for Stubborn {
    fn run(&self, _: &Command, _: &AtomicBool) -> Result<Captured, Failed> {
        let _ = self.0.send(());
        let end = Instant::now() + Duration::from_secs(20);
        while !self.1.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        Err(Failed {
            error: RunError::Cancelled,
            stderr: None,
        })
    }
}

#[test]
fn a_list_that_is_still_read_holds_the_plugin_after_the_window_closed() {
    let mut s = pods();
    let (started, rx) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    s.app.plugin_runner = Some(Arc::new(Stubborn(started, release.clone())));
    open(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('y'));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    rx.recv_timeout(Duration::from_secs(30))
        .expect("not started");
    press(&mut s.app, KeyCode::Char('q'));
    s.app.tick();
    assert!(s.app.plugin.is_none());
    assert!(!taken_alone(s.cfg.path()), "the command still runs");
    release.store(true, Ordering::SeqCst);
    let end = Instant::now() + Duration::from_secs(30);
    while !taken_alone(s.cfg.path()) {
        assert!(Instant::now() < end, "not let go");
        std::thread::sleep(Duration::from_millis(2));
    }
}
