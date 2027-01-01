//! HDIR-482: the actions of a plugin. The runner is a fake, but for one test
//! whose script only prints; no other program is ever started.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::job_window::{advance, fake_mono, tick_until};
use super::plugin_tests::allowed;
use super::*;
use crate::clipboard::{ClipRunner, OsCommand, Platform};
use crate::launcher::Launcher;
use crate::plugin::run::fake::Fake;
use crate::plugin::run::{Command, Runner};
use crate::preview_hook::{Captured, Failed, RunError};

const PODS: &str = r#"api = 1
title = "파드 목록"
list = ["./list.sh"]
columns = ["이름", "상태"]
refresh_secs = 5
[[actions]]
key = "l"
title = "로그보기"
run = ["./list.sh", "logs", "--", "{id}"]
show = "view"
[[actions]]
key = "s"
title = "재시작함"
run = ["./list.sh", "restart", "--", "{id}", "{dir}"]
show = "quiet"
[[actions]]
key = "d"
title = "삭제함"
run = ["./list.sh", "delete", "--", "{id}"]
show = "quiet"
[[actions]]
key = "e"
title = "셸열기"
run = ["./list.sh", "exec", "--", "{id}"]
show = "screen"
[[actions]]
key = "v"
title = "바로함"
run = ["./list.sh", "now", "--", "{id}"]
show = "quiet"
ask = false
[[actions]]
key = "r"
title = "예약키"
run = ["./list.sh", "kept", "--", "{id}"]
show = "view"
"#;

const ROWS: &str = "web-1\tRunning\nweb-2\tPending\n한글 'db\tRunning\n";

struct Setup {
    files: TempDir,
    cfg: TempDir,
    fake: Arc<Fake>,
    app: App,
}

fn setup_with(toml: &str, rows: &str) -> Setup {
    let files = tempfile::tempdir().unwrap();
    fs::write(files.path().join("a.txt"), "A").unwrap();
    let cfg = tempfile::tempdir().unwrap();
    allowed(cfg.path(), "pods", toml);
    let fake = Fake::answering(rows);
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

fn settle(app: &mut App) {
    tick_until(app, "the plugin window", |a| !a.plugin_busy());
    app.tick();
}

/// The table of the one plugin, read once.
fn table_of(toml: &str, rows: &str) -> Setup {
    let mut s = setup_with(toml, rows);
    let _ = draw_text(&mut s.app, 80, 24);
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);
    s
}

fn table() -> Setup {
    table_of(PODS, ROWS)
}

fn key_(app: &mut App, c: char) {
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

fn screen(app: &mut App) -> String {
    draw_text(app, 80, 24)
}

/// The argv after the program of everything that ran.
fn ran(fake: &Fake) -> Vec<Vec<String>> {
    let all = fake.ran.lock().unwrap();
    all.iter()
        .map(|c| {
            let words = c.argv.iter().skip(1);
            words.map(|w| w.to_string_lossy().into_owned()).collect()
        })
        .collect()
}

fn red(app: &App) -> bool {
    match &app.dialog {
        Some((Dialog::Choice { danger, .. }, _)) => *danger,
        other => panic!("no question: {}", other.is_some()),
    }
}

#[test]
fn enter_on_a_row_lists_every_action_and_starts_nothing() {
    let mut s = table();
    press(&mut s.app, KeyCode::Enter);
    let text = screen(&mut s.app);
    for title in [
        "로그보기",
        "재시작함",
        "삭제함",
        "셸열기",
        "바로함",
        "예약키",
    ] {
        assert!(text.contains(title), "{title}:\n{text}");
    }
    assert!(text.contains("web-1"), "{text}");
    assert!(s.app.dialog.is_none());
    assert_eq!(s.fake.count(), 1);
    // Esc goes back to the rows, not out of the plugin
    press(&mut s.app, KeyCode::Esc);
    let text = screen(&mut s.app);
    assert!(text.contains("web-2") && !text.contains("예약키"), "{text}");
}

#[test]
fn an_action_is_picked_from_the_list_with_enter() {
    let mut s = table();
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Enter);
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    let (dialog, _) = s.app.dialog.as_ref().expect("asked");
    let text = format!("{dialog:?}");
    assert!(text.contains("restart -- web-2"), "{text}");
}

#[test]
fn one_action_only_asks_at_once() {
    let one = PODS.split("[[actions]]\nkey = \"s\"").next().unwrap();
    let one = one.replace("show = \"view\"", "show = \"quiet\"");
    let mut s = table_of(&one, ROWS);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_some());
    assert_eq!(s.fake.count(), 1);
}

#[test]
fn a_quiet_action_shows_the_command_and_a_bare_enter_runs_nothing() {
    let mut s = table();
    key_(&mut s.app, 's');
    // (on the screen a long folder may part the words)
    let asked = format!("{:?}", s.app.dialog.as_ref().expect("asked").0);
    assert!(asked.contains("restart -- web-1"), "{asked}");
    let text: String = screen(&mut s.app).split_whitespace().collect();
    assert!(text.contains("list.sh") && text.contains("web-1"), "{text}");
    assert!(!red(&s.app));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_none());
    assert_eq!(s.fake.count(), 1);
}

/// The lines of the question.
fn asked(app: &App) -> Vec<String> {
    match &app.dialog {
        Some((Dialog::Choice { message, .. }, _)) => message.clone(),
        other => panic!("no question: {}", other.is_some()),
    }
}

/// An id may be a mere number: the question says what row it is.
#[test]
fn the_question_shows_the_row_that_was_chosen() {
    let mut s = table();
    press(&mut s.app, KeyCode::Down);
    key_(&mut s.app, 's');
    assert_eq!(asked(&s.app)[2], "고른 줄: web-2 · Pending");
    press(&mut s.app, KeyCode::Esc);
    settle(&mut s.app);
    // red ones too, and the one that is picked from the list of actions, of
    // the row it was opened on
    key_(&mut s.app, 'd');
    assert!(red(&s.app));
    assert_eq!(asked(&s.app)[2], "고른 줄: web-2 · Pending");
    press(&mut s.app, KeyCode::Esc);
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert_eq!(asked(&s.app)[2], "고른 줄: web-2 · Pending");
}

/// The cells are the plugin's text: no control character, no second line, and
/// not so much that the command does not fit.
#[test]
fn the_row_in_the_question_is_one_clean_line() {
    let long = "x".repeat(5000);
    let rows = format!("web-1\ta\u{1b}[31mb\u{202e}c{long}\n");
    let mut s = table_of(PODS, &rows);
    key_(&mut s.app, 'd');
    let line = asked(&s.app)[2].clone();
    assert!(line.starts_with("고른 줄: web-1 · a"), "{line:?}");
    assert!(
        !line.chars().any(|c| c.is_control() || c == '\u{202e}'),
        "{line:?}"
    );
    assert!(line.chars().count() <= 220, "{}", line.chars().count());
    assert!(line.ends_with('…'), "{line:?}");
    // (a yes is only taken where the whole command is in view)
    let text = screen(&mut s.app);
    yes(&mut s.app);
    assert!(s.app.dialog.is_none(), "{:?}\n{text}", s.app.status);
    assert_eq!(ran(&s.fake)[1][2], "web-1");
}

/// Wide letters take two columns: the row leaves the command its room.
#[test]
fn a_row_of_wide_letters_does_not_keep_one_from_answering() {
    let id = "가".repeat(200);
    for key in ['s', 'd'] {
        let mut s = table_of(PODS, &format!("{id}\t{}\n", "나".repeat(200)));
        key_(&mut s.app, key);
        let text = screen(&mut s.app);
        assert!(asked(&s.app)[2].starts_with("고른 줄: 가"), "{text}");
        yes(&mut s.app);
        let said = s.app.status.clone();
        assert!(s.app.dialog.is_none(), "{key}: {said:?}\n{text}");
        assert_eq!(ran(&s.fake)[1][2], id, "{key}");
    }
}

/// What does not work on a row does not speak of one.
#[test]
fn an_action_that_takes_no_row_shows_none() {
    let toml = PODS.replace("\"restart\", \"--\", \"{id}\", \"{dir}\"", "\"restart\"");
    assert_ne!(toml, PODS);
    let mut s = table_of(&toml, ROWS);
    key_(&mut s.app, 's');
    let lines = asked(&s.app);
    assert!(!lines.iter().any(|l| l.contains("고른 줄")), "{lines:?}");
}

#[test]
fn an_enter_that_follows_y_at_once_is_not_a_yes() {
    let mut s = table();
    key_(&mut s.app, 's');
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('y'));
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert!(s.app.dialog.is_some());
    assert_eq!(s.fake.count(), 1);
}

#[test]
fn after_the_yes_the_command_runs_once_and_the_list_is_read_again() {
    let mut s = table();
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Down);
    key_(&mut s.app, 's');
    yes(&mut s.app);
    settle(&mut s.app);
    let all = ran(&s.fake);
    assert_eq!(all.len(), 3, "{all:?}");
    let dir = s.app.panels[0].cwd.to_string_lossy().into_owned();
    assert_eq!(all[1], ["restart", "--", "한글 'db", &dir]);
    assert!(all[2].is_empty());
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("재시작함"), "{said}");
}

#[test]
fn ask_false_runs_at_once() {
    let mut s = table();
    key_(&mut s.app, 'v');
    settle(&mut s.app);
    assert!(s.app.dialog.is_none());
    assert_eq!(ran(&s.fake)[1], ["now", "--", "web-1"]);
}

/// A terminal sends the repeats of a held key as presses.
#[test]
fn a_held_key_runs_an_action_once() {
    let mut s = table();
    s.app.ask_guard = Duration::from_millis(700);
    let count = |s: &mut Setup| {
        settle(&mut s.app);
        let ran = ran(&s.fake);
        ran.iter().filter(|a| a.iter().any(|w| w == "now")).count()
    };
    press(&mut s.app, KeyCode::Char('v'));
    assert_eq!(count(&mut s), 1);
    advance(500);
    for _ in 0..5 {
        press(&mut s.app, KeyCode::Char('v'));
        assert_eq!(count(&mut s), 1, "held");
        advance(50);
    }
    // let go, and pressed again
    advance(1000);
    press(&mut s.app, KeyCode::Char('v'));
    assert_eq!(count(&mut s), 2);
    // on another row it is another press
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Char('v'));
    assert_eq!(count(&mut s), 3);
    // Enter in the list of the actions neither opens it again nor picks
    advance(1000);
    press(&mut s.app, KeyCode::Enter);
    for _ in 0..4 {
        press(&mut s.app, KeyCode::Down);
    }
    press(&mut s.app, KeyCode::Enter);
    assert_eq!(count(&mut s), 4);
    let all = s.fake.count();
    advance(500);
    for _ in 0..3 {
        press(&mut s.app, KeyCode::Enter);
        settle(&mut s.app);
        advance(50);
    }
    assert_eq!(s.fake.count(), all);
    assert!(s.app.viewer.is_none() && s.app.dialog.is_none());
}

/// HDIR-484: the letters of a pasted text.
#[test]
fn a_pasted_key_starts_no_action_and_answers_no_question() {
    let mut s = table();
    for c in ['v', 'l', 'e', 'd'] {
        s.app.burst = true;
        press(&mut s.app, KeyCode::Char(c));
        s.app.burst = false;
        settle(&mut s.app);
        let said = s.app.status.clone().unwrap_or_default();
        assert!(said.contains("한꺼번에"), "{c}: {said}");
        assert!(s.app.dialog.is_none() && s.app.viewer.is_none(), "{c}");
        assert_eq!(s.fake.count(), 1, "{c}");
    }
    // from the list of the actions too
    press(&mut s.app, KeyCode::Enter);
    s.app.burst = true;
    press(&mut s.app, KeyCode::Enter);
    s.app.burst = false;
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);

    // the question of one that was asked for is left as it is
    key_(&mut s.app, 'd');
    wait_guard(&mut s.app);
    s.app.burst = true;
    press(&mut s.app, KeyCode::Char('y'));
    press(&mut s.app, KeyCode::Enter);
    s.app.burst = false;
    settle(&mut s.app);
    assert!(red(&s.app));
    assert_eq!(s.fake.count(), 1);
    // and the user's own keys answer it
    yes(&mut s.app);
    settle(&mut s.app);
    assert_eq!(ran(&s.fake)[1], ["delete", "--", "web-1"]);
}

#[test]
fn the_key_d_and_danger_ask_in_red() {
    let mut s = table();
    key_(&mut s.app, 'd');
    assert!(red(&s.app));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);

    let danger = PODS.replace(
        "title = \"재시작함\"",
        "title = \"재시작함\"\ndanger = true",
    );
    let mut s = table_of(&danger, ROWS);
    key_(&mut s.app, 's');
    assert!(red(&s.app));
    yes(&mut s.app);
    assert_eq!(ran(&s.fake)[1][0], "restart");
}

#[test]
fn a_command_that_does_not_show_whole_cannot_be_answered_yes() {
    let long = format!("{}끝\tRunning\n", "a".repeat(3000));
    for key in ['s', 'd'] {
        let mut s = table_of(PODS, &long);
        key_(&mut s.app, key);
        let _ = screen(&mut s.app);
        yes(&mut s.app);
        assert!(s.app.dialog.is_some(), "{key}");
        assert_eq!(s.fake.count(), 1, "{key}");
        let said = s.app.status.clone().unwrap_or_default();
        assert!(said.contains("터미널이 너무 작아"), "{key}: {said}");
    }
}

#[test]
fn a_long_id_that_fits_is_shown_whole_and_can_be_answered() {
    let id = format!("{}끝", "b".repeat(200));
    for key in ['s', 'd'] {
        let mut s = table_of(PODS, &format!("{id}\tRunning\n"));
        key_(&mut s.app, key);
        let text = screen(&mut s.app);
        // the box of the question only: the panel cuts its own path
        let rows: Vec<&str> = text.lines().filter(|l| l.starts_with("  │")).collect();
        let inside = rows.iter().filter_map(|l| l.split('│').nth(1));
        // (where a line ends depends on the length of the temporary folder)
        let shown = inside.map(str::trim).collect::<String>().replace(' ', "");
        assert!(shown.contains(&format!("--{id}")), "{key}:\n{text}");
        yes(&mut s.app);
        assert_eq!(ran(&s.fake)[1][2], id, "{key}");
    }
}

#[test]
fn a_changed_file_asks_the_first_question_and_the_action_does_not_go_on() {
    let mut s = table();
    fs::write(s.cfg.path().join("plugins/pods/list.sh"), "other").unwrap();
    key_(&mut s.app, 'v');
    settle(&mut s.app);
    let (dialog, _) = s.app.dialog.as_ref().expect("asked");
    assert!(format!("{dialog:?}").contains("list: "));
    assert_eq!(s.fake.count(), 1);
    yes(&mut s.app);
    settle(&mut s.app);
    let all = ran(&s.fake);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all[1].is_empty(), "only the list: {all:?}");
}

#[test]
fn a_file_changed_while_the_command_was_being_read_stops_it() {
    let mut s = table();
    key_(&mut s.app, 's');
    fs::write(s.cfg.path().join("plugins/pods/list.sh"), "other").unwrap();
    yes(&mut s.app);
    assert_eq!(s.fake.count(), 1);
}

#[test]
fn the_row_stays_the_one_that_was_seen_and_nothing_refreshes_meanwhile() {
    let mut s = table();
    key_(&mut s.app, 's');
    s.fake.say(Ok("other\tRunning\n"));
    advance(20_000);
    s.app.note_input();
    s.app.tick();
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1, "read under a question");
    yes(&mut s.app);
    settle(&mut s.app);
    assert_eq!(ran(&s.fake)[1][2], "web-1");
}

#[test]
fn nothing_refreshes_while_the_actions_are_listed() {
    let mut s = table();
    press(&mut s.app, KeyCode::Enter);
    advance(20_000);
    s.app.note_input();
    s.app.tick();
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);
}

#[test]
fn a_view_action_opens_the_viewer_with_the_controls_taken_out() {
    let mut s = table();
    s.fake.say(Ok("one\u{1b}]0;evil\u{7}\ntwo 한글\u{202e}\n"));
    key_(&mut s.app, 'l');
    settle(&mut s.app);
    assert!(s.app.viewer.is_some(), "{:?}", s.app.status);
    let text = screen(&mut s.app);
    assert!(text.contains("two 한글"), "{text}");
    assert!(
        !text.contains("evil") && !text.contains('\u{202e}'),
        "{text}"
    );
    press(&mut s.app, KeyCode::F(4));
    assert!(s.app.pending_edit.is_none());
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.viewer.is_none() && s.app.plugin.is_some());
}

#[test]
fn a_view_that_is_cut_or_empty_says_so() {
    let mut s = table();
    s.fake.say(Ok(&"line\n".repeat(6000)));
    key_(&mut s.app, 'l');
    settle(&mut s.app);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("잘"), "{said}");
    press(&mut s.app, KeyCode::Esc);
    s.fake.say(Ok(""));
    key_(&mut s.app, 'l');
    settle(&mut s.app);
    assert!(s.app.viewer.is_none());
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("출력이 없음"), "{said}");
}

#[test]
fn a_failed_action_says_the_first_line_and_is_recorded() {
    let mut s = table();
    s.fake.say(Err("no such pod"));
    key_(&mut s.app, 'v');
    settle(&mut s.app);
    settle(&mut s.app);
    assert!(!s.app.fail_box.is_empty());
    let text = screen(&mut s.app);
    assert!(text.contains("no such pod"), "{text}");
    assert!(s.app.flush_failure_log(Duration::from_secs(10)));
    let log = crate::failure_log::read(s.cfg.path());
    // (the list, read again, fails with the same fake and is logged as such)
    let of_actions: Vec<_> = log
        .iter()
        .filter(|e| e.title == "플러그인 동작 실패")
        .collect();
    assert_eq!(of_actions.len(), 1, "{log:?}");
    assert!(of_actions[0].summary.contains("바로함"), "{log:?}");
}

/// Lists at once; an action stays until it is let go or cancelled.
#[derive(Default)]
struct Held {
    started: Mutex<Vec<Vec<std::ffi::OsString>>>,
    release: AtomicBool,
    cancelled: AtomicBool,
}

impl Runner for Held {
    fn run(&self, command: &Command, cancel: &AtomicBool) -> Result<Captured, Failed> {
        self.started.lock().unwrap().push(command.argv.clone());
        while command.argv.len() > 1 && !self.release.load(Ordering::SeqCst) {
            if cancel.load(Ordering::SeqCst) {
                self.cancelled.store(true, Ordering::SeqCst);
                return Err(Failed {
                    error: RunError::Cancelled,
                    stderr: None,
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(Captured {
            bytes: b"web-1\tRunning\n".to_vec(),
            truncated: false,
        })
    }
}

fn held() -> (Setup, Arc<Held>) {
    let mut s = table();
    let held = Arc::new(Held::default());
    s.app.plugin_runner = Some(held.clone());
    // a window that has the new runner
    press(&mut s.app, KeyCode::Char('q'));
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    (s, held)
}

fn until(app: &mut App, what: &str, done: impl Fn() -> bool) {
    tick_until(app, what, |_| done());
}

#[test]
fn closing_the_window_stops_a_view() {
    let (mut s, held) = held();
    press(&mut s.app, KeyCode::Char('l'));
    until(&mut s.app, "started", || {
        held.started.lock().unwrap().len() == 2
    });
    press(&mut s.app, KeyCode::Char('q'));
    until(&mut s.app, "stopped", || {
        held.cancelled.load(Ordering::SeqCst)
    });
    assert!(s.app.viewer.is_none() && !s.app.quit_refused());
}

#[test]
fn closing_the_window_leaves_a_quiet_action_to_finish_and_says_so() {
    let (mut s, held) = held();
    press(&mut s.app, KeyCode::Char('v'));
    until(&mut s.app, "started", || {
        held.started.lock().unwrap().len() == 2
    });
    press(&mut s.app, KeyCode::Char('q'));
    s.app.tick();
    assert!(!held.cancelled.load(Ordering::SeqCst));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("바로함"), "{said}");
    held.release.store(true, Ordering::SeqCst);
    tick_until(&mut s.app, "done", |a| !a.quit_refused());
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("끝남") && said.contains("바로함"), "{said}");
}

#[test]
fn one_quiet_action_at_a_time_and_the_window_says_that_it_runs() {
    let (mut s, held) = held();
    press(&mut s.app, KeyCode::Char('v'));
    until(&mut s.app, "started", || {
        held.started.lock().unwrap().len() == 2
    });
    // (the command may have begun before the first tick, which tells the window)
    s.app.tick();
    let text = screen(&mut s.app);
    assert!(
        text.contains("실행 중") && text.contains("바로함"),
        "{text}"
    );
    press(&mut s.app, KeyCode::Char('v'));
    s.app.tick();
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("실행 중"), "{said}");
    assert_eq!(held.started.lock().unwrap().len(), 2);
    held.release.store(true, Ordering::SeqCst);
}

#[test]
fn quitting_while_a_quiet_action_runs_is_refused_and_names_it() {
    let (mut s, held) = held();
    press(&mut s.app, KeyCode::Char('v'));
    until(&mut s.app, "started", || {
        held.started.lock().unwrap().len() == 2
    });
    assert!(s.app.quit_refused());
    let lines = s.app.cut_short_lines().join("\n");
    assert!(lines.contains("바로함"), "{lines}");
    s.app.abort_jobs();
    until(&mut s.app, "stopped", || {
        held.cancelled.load(Ordering::SeqCst)
    });
}

/// The argv, folder and environment of a program.
type Given = (Vec<String>, PathBuf, Vec<(String, String)>);

/// Keeps what the terminal was given.
#[derive(Default)]
struct Term(Mutex<Vec<Given>>, Mutex<Vec<String>>);

impl Launcher for Term {
    fn run(&self, _: &[std::ffi::OsString], _: &Path) -> Result<(), String> {
        panic!("not this way")
    }
    fn spawn_detached(&self, _: &[std::ffi::OsString], _: &Path) -> Result<(), String> {
        panic!("not this way")
    }
    fn wait_key(&self) {}
    fn run_shell_env_without(
        &self,
        argv: &[std::ffi::OsString],
        cwd: &Path,
        env: &[(std::ffi::OsString, std::ffi::OsString)],
        without: &[&str],
    ) -> Result<i32, String> {
        let names = without.iter().map(|n| n.to_string());
        self.1.lock().unwrap().extend(names);
        self.run_shell_env(argv, cwd, env)
    }
    fn run_shell_env(
        &self,
        argv: &[std::ffi::OsString],
        cwd: &Path,
        env: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> Result<i32, String> {
        let text = |w: &std::ffi::OsString| w.to_string_lossy().into_owned();
        self.0.lock().unwrap().push((
            argv.iter().map(text).collect(),
            cwd.to_path_buf(),
            env.iter().map(|(n, v)| (text(n), text(v))).collect(),
        ));
        Ok(0)
    }
}

#[test]
fn a_screen_action_takes_the_terminal_after_the_yes_and_the_list_is_read_again() {
    let mut s = table();
    let term = Arc::new(Term::default());
    s.app.launcher = term.clone();
    press(&mut s.app, KeyCode::Down);
    key_(&mut s.app, 'e');
    assert!(!s.app.has_pending_run(), "before the yes");
    yes(&mut s.app);
    settle(&mut s.app);
    assert!(s.app.has_pending_run());
    s.app.run_pending(|f| Ok(f()));
    settle(&mut s.app);
    let got = term.0.lock().unwrap().clone();
    let (argv, cwd, env) = &got[0];
    assert_eq!(&argv[1..], ["exec", "--", "web-2"]);
    let plugin = s.cfg.path().join("plugins/pods");
    assert_eq!(cwd, &plugin);
    let dir = s.app.panels[0].cwd.to_string_lossy().into_owned();
    assert!(env.contains(&("HDIR_DIR".into(), dir)), "{env:?}");
    assert!(
        env.contains(&("HDIR_PLUGIN_API".into(), "1".into())),
        "{env:?}"
    );
    let data = s.cfg.path().join("plugin-data").join("pods");
    assert!(data.is_dir());
    let data = data.to_string_lossy().into_owned();
    assert!(env.contains(&("HDIR_PLUGIN_DATA".into(), data)), "{env:?}");
    // the list, then the list again: the worker ran no action
    assert_eq!(ran(&s.fake), [Vec::<String>::new(), Vec::new()]);
}

#[test]
fn a_screen_action_of_a_plugin_without_a_data_folder_takes_the_variable_out() {
    let mut s = setup_with(PODS, ROWS);
    // a folder name that is no plugin name
    fs::remove_dir_all(s.cfg.path().join("plugins/pods")).unwrap();
    allowed(s.cfg.path(), "my_pods", PODS);
    let term = Arc::new(Term::default());
    s.app.launcher = term.clone();
    let _ = draw_text(&mut s.app, 80, 24);
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Down);
    key_(&mut s.app, 'e');
    yes(&mut s.app);
    settle(&mut s.app);
    s.app.run_pending(|f| Ok(f()));
    settle(&mut s.app);
    let gone = term.1.lock().unwrap().clone();
    assert!(gone.contains(&"HDIR_PLUGIN_DATA".into()), "{gone:?}");
    let got = term.0.lock().unwrap().clone();
    let env = &got[0].2;
    assert!(env.iter().all(|(n, _)| n != "HDIR_PLUGIN_DATA"), "{env:?}");
}

#[derive(Default)]
struct Clip(Mutex<Vec<String>>);

impl ClipRunner for Clip {
    fn run(&self, _: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        let text = String::from_utf8_lossy(&stdin).into_owned();
        self.0.lock().unwrap().push(text);
        Ok(())
    }
}

#[test]
fn y_copies_the_id_of_the_row() {
    let mut s = table();
    let clip = Arc::new(Clip::default());
    s.app.clip_runner = clip.clone();
    s.app.clip_env.os = crate::clipboard::os_commands(Platform::Mac, false, false, |_| true);
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Char('y'));
    tick_until(&mut s.app, "the clipboard", |_| {
        !clip.0.lock().unwrap().is_empty()
    });
    assert_eq!(*clip.0.lock().unwrap(), ["한글 'db"]);
}

#[test]
fn o_opens_the_path_of_the_row_in_the_panel() {
    let outside = tempfile::tempdir().unwrap();
    let sub = outside.path().join("한 글");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("a 'q'.txt"), "x").unwrap();
    let rows = serde_json::json!({"rows": [
        {"id": "dir", "cells": ["dir"], "path": sub},
        {"id": "file", "cells": ["file"], "path": sub.join("a 'q'.txt")},
        {"id": "gone", "cells": ["gone"], "path": outside.path().join("no")},
        {"id": "none", "cells": ["none"], "path": "relative"},
    ]});
    let json = PODS.replace("columns", "format = \"json\"\ncolumns");
    let mut s = table_of(&json, &rows.to_string());
    let started = s.app.panels[0].cwd.clone();
    let went = |s: &mut Setup, downs: usize| {
        press(&mut s.app, KeyCode::Home);
        for _ in 0..downs {
            press(&mut s.app, KeyCode::Down);
        }
        s.app.status = None;
        key_(&mut s.app, 'o');
        settle(&mut s.app);
        s.app.status.clone().unwrap_or_default()
    };
    let said = went(&mut s, 2);
    assert!(said.contains("없는 경로"), "{said}");
    let said = went(&mut s, 3);
    assert!(said.contains("경로가 없음"), "{said}");
    assert_eq!(s.app.panels[0].cwd, started);
    went(&mut s, 0);
    tick_until(&mut s.app, "the folder", |a| a.panels[0].cwd == sub);
    went(&mut s, 1);
    tick_until(&mut s.app, "the file", |a| {
        a.panels[0]
            .current()
            .is_some_and(|e| e.os_name == "a 'q'.txt")
    });
    drop(s.files);
}

#[test]
fn the_hint_names_the_keys_of_the_actions_after_hdirs_own() {
    let mut s = table();
    let text = draw_text(&mut s.app, 200, 24);
    let hint = text.lines().find(|l| l.contains("로그보기")).expect(&text);
    assert!(
        hint.find("Esc").unwrap() < hint.find("로그보기").unwrap(),
        "{hint}"
    );
    // where there is little room, that there are actions at all
    let text = draw_text(&mut s.app, 110, 30);
    assert!(text.contains("Enter:동작"), "{text}");
    // none to be had, none named
    let bare = PODS.split("[[actions]]").next().unwrap();
    let mut s = table_of(bare, ROWS);
    let text = draw_text(&mut s.app, 200, 24);
    assert!(!text.contains("동작"), "{text}");
}

fn labels(app: &mut App) -> Vec<String> {
    app.open_command_palette();
    let palette = app.palette.as_ref().unwrap();
    let all = palette.rows_shown();
    let labels = all.iter().map(|e| e.label().to_string()).collect();
    app.palette = None;
    labels
}

fn titles_read(app: &mut App) {
    app.tick();
    tick_until(app, "the titles", |a| !a.plugin_titles_busy());
    app.tick();
}

#[test]
fn the_palette_lists_every_plugin_and_opens_its_table() {
    let mut s = setup_with(PODS, ROWS);
    allowed(s.cfg.path(), "svc", &PODS.replace("파드 목록", "서비스들"));
    fs::create_dir_all(s.cfg.path().join("plugins/broken")).unwrap();
    titles_read(&mut s.app);
    let all = labels(&mut s.app);
    let plugins: Vec<&String> = all.iter().filter(|l| l.starts_with("플러그인: ")).collect();
    assert_eq!(plugins, ["플러그인: 파드 목록", "플러그인: 서비스들"]);
    assert_eq!(s.fake.count(), 0);
    s.app.open_command_palette();
    typed(&mut s.app, "서비스들");
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);
    assert_eq!(s.fake.last().cwd, s.cfg.path().join("plugins/svc"));
    assert!(screen(&mut s.app).contains("서비스들"));
    // and from the window of one to another
    press(&mut s.app, KeyCode::Tab);
    s.app.open_command_palette();
    typed(&mut s.app, "파드 목록");
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    settle(&mut s.app);
    let text = screen(&mut s.app);
    assert!(text.contains("파드 목록"), "{:?}\n{text}", s.app.status);
    assert!(!text.contains("서비스들"), "{text}");
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn the_palette_opens_no_table_where_there_is_no_folder_to_name() {
    let mut s = setup_with(PODS, ROWS);
    titles_read(&mut s.app);
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Tab);
    let arch = Arc::new(crate::archive_io::ArchiveSession::new(
        s.files.path().join("a.zip"),
        crate::archive::Kind::Zip,
    ));
    s.app.panels[0].location = Location::Archive(arch);
    s.app.open_command_palette();
    typed(&mut s.app, "파드 목록");
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    settle(&mut s.app);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("압축"), "{said}");
    assert!(s.app.dialog.is_none());
    assert_eq!(s.fake.count(), 0);
}

#[test]
fn an_open_palette_does_not_change_and_r_reads_the_titles_again() {
    let mut s = setup_with(PODS, ROWS);
    s.app.open_command_palette();
    let rows = |a: &App| a.palette.as_ref().unwrap().rows_shown().len();
    let before = rows(&s.app);
    titles_read(&mut s.app);
    assert_eq!(rows(&s.app), before);
    s.app.palette = None;
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    allowed(s.cfg.path(), "svc", &PODS.replace("파드 목록", "새 것"));
    press(&mut s.app, KeyCode::Char('r'));
    settle(&mut s.app);
    assert!(labels(&mut s.app).contains(&"플러그인: 새 것".to_string()));
}

#[test]
fn with_no_plugins_folder_the_palette_has_no_entry_of_one() {
    let mut s = setup_with(PODS, ROWS);
    fs::remove_dir_all(s.cfg.path().join("plugins")).unwrap();
    titles_read(&mut s.app);
    assert!(
        !labels(&mut s.app)
            .iter()
            .any(|l| l.starts_with("플러그인: "))
    );
}

/// The one test that starts processes: a script of its own, which only prints.
#[cfg(unix)]
#[test]
fn a_real_script_is_run_for_each_kind_of_action() {
    let script = "#!/bin/sh\nif [ $# = 0 ]; then echo row-1; else echo \"did $1 $3\"; fi\n";
    let mut s = setup_with(PODS, ROWS);
    let dir = s.cfg.path().join("plugins/pods");
    crate::testutil::write_script(&dir.join("list.sh"), script);
    s.app.plugin_runner = None;
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    // the script is not the one that was allowed
    yes(&mut s.app);
    settle(&mut s.app);
    key_(&mut s.app, 'l');
    settle(&mut s.app);
    assert!(screen(&mut s.app).contains("did logs row-1"));
    press(&mut s.app, KeyCode::Esc);
    key_(&mut s.app, 'v');
    settle(&mut s.app);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("끝남"), "{said}");
    key_(&mut s.app, 'e');
    yes(&mut s.app);
    settle(&mut s.app);
    assert!(s.app.has_pending_run());
    s.app.run_pending(|f| Ok(f()));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("끝남"), "{said}");
}

fn running() -> (Setup, Arc<Held>) {
    let (mut s, held) = held();
    press(&mut s.app, KeyCode::Char('v'));
    until(&mut s.app, "started", || {
        held.started.lock().unwrap().len() == 2
    });
    (s, held)
}

#[test]
fn esc_asks_before_it_stops_a_quiet_action_and_a_bare_enter_goes_on() {
    let (mut s, held) = running();
    let text = draw_text(&mut s.app, 100, 24);
    assert!(
        text.contains("Esc 중지") || text.contains("Esc:중지"),
        "{text}"
    );
    press(&mut s.app, KeyCode::Esc);
    let asked = format!("{:?}", s.app.dialog.as_ref().expect("asked").0);
    assert!(asked.contains("바로함"), "{asked}");
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    s.app.tick();
    assert!(s.app.dialog.is_none() && s.app.plugin.is_some());
    assert!(!held.cancelled.load(Ordering::SeqCst));
    assert!(s.app.quit_refused(), "still runs");
    held.release.store(true, Ordering::SeqCst);
}

#[test]
fn after_the_yes_the_action_is_stopped_and_that_is_no_failure() {
    let (mut s, held) = running();
    // from the window opened again too
    press(&mut s.app, KeyCode::Char('q'));
    for c in ['\\', 'x', '+'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    s.app.tick();
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.dialog.is_some(), "not asked");
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Char('y'));
    wait_guard(&mut s.app);
    press(&mut s.app, KeyCode::Enter);
    until(&mut s.app, "stopped", || {
        held.cancelled.load(Ordering::SeqCst)
    });
    tick_until(&mut s.app, "done", |a| !a.quit_refused());
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("중지함") && said.contains("바로함"), "{said}");
    assert!(s.app.fail_box.is_empty());
    assert!(s.app.flush_failure_log(Duration::from_secs(10)));
    let log = crate::failure_log::read(s.cfg.path());
    assert!(
        log.iter().all(|e| e.title != "플러그인 동작 실패"),
        "{log:?}"
    );
}

fn taken_alone(s: &Setup) -> bool {
    crate::plugin::install::alone(s.cfg.path(), "pods").is_ok()
}

#[test]
fn an_action_that_goes_on_holds_its_plugin_after_the_window_closed() {
    let (mut s, held) = held();
    assert!(!taken_alone(&s), "the window is open");
    press(&mut s.app, KeyCode::Char('v'));
    until(&mut s.app, "started", || {
        held.started.lock().unwrap().len() == 2
    });
    press(&mut s.app, KeyCode::Char('q'));
    s.app.tick();
    assert!(s.app.plugin.is_none());
    assert!(!taken_alone(&s), "the action still runs");
    held.release.store(true, Ordering::SeqCst);
    tick_until(&mut s.app, "done", |a| !a.quit_refused());
    let cfg = s.cfg.path().to_path_buf();
    tick_until(&mut s.app, "let go", |_| {
        crate::plugin::install::alone(&cfg, "pods").is_ok()
    });
}

#[test]
fn a_command_that_waits_for_the_terminal_holds_its_plugin() {
    let mut s = table();
    s.app.launcher = Arc::new(Term::default());
    press(&mut s.app, KeyCode::Down);
    key_(&mut s.app, 'e');
    yes(&mut s.app);
    settle(&mut s.app);
    press(&mut s.app, KeyCode::Char('q'));
    assert!(s.app.plugin.is_none() && s.app.has_pending_run());
    assert!(!taken_alone(&s), "it is still to run");
    s.app.run_pending(|f| Ok(f()));
    settle(&mut s.app);
    assert!(taken_alone(&s));
}

// --- what an action asks for first (HDIR-550) ---

const REQUEST: &str = r#"api = 1
title = "요청"
list = ["./list.sh"]
[[actions]]
key = "n"
title = "보내기"
run = ["./list.sh", "ask"]
show = "view"
[[actions.fields]]
name = "method"
label = "메서드"
choices = ["GET", "POST"]
[[actions.fields]]
name = "url"
label = "주소"
required = true
[[actions.fields]]
name = "body"
label = "본문"
lines = 4
[[actions]]
key = "s"
title = "저장"
run = ["./list.sh", "save"]
show = "quiet"
[[actions.fields]]
name = "note"
label = "메모"
"#;

/// What the fields of the command that ran last were.
fn given(fake: &Fake) -> Vec<(String, String)> {
    let env = fake.last().env;
    let text = |s: &std::ffi::OsString| s.to_str().unwrap().to_string();
    env.iter()
        .filter(|(n, _)| text(n).starts_with("HDIR_FIELD_"))
        .map(|(n, v)| (text(n), v.as_ref().map(text).unwrap()))
        .collect()
}

fn enter_later(app: &mut App) {
    advance(1000);
    press(app, KeyCode::Enter);
    settle(app);
}

#[test]
fn what_is_typed_in_the_form_goes_into_the_environment_and_not_into_the_command() {
    // (a list of nothing: the action needs no row)
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 'n');
    // (a cell of a wide letter that the form has cut is no matter here)
    let shown = screen(&mut s.app);
    for want in ["보내기", "메서드 │ < GET >", ">주소", "본문", "[ 실행 ]"] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    assert_eq!(s.fake.count(), 1, "nothing runs before it is filled in");
    // letters that are keys of the window, and the leader, are text here
    typed(&mut s.app, "http://a/q\\n?r");
    enter_later(&mut s.app);
    assert_eq!(s.fake.count(), 1);
    enter_later(&mut s.app);
    assert_eq!(ran(&s.fake).last().unwrap(), &["ask"]);
    let pair = |n: &str, v: &str| (format!("HDIR_FIELD_{n}"), v.to_string());
    let want = [
        pair("METHOD", "GET"),
        pair("URL", "http://a/q\\n?r"),
        pair("BODY", ""),
    ];
    assert_eq!(given(&s.fake), want);
    assert!(s.app.plugin_acts.form.is_none());
}

#[test]
fn the_form_has_the_text_again_until_hdir_ends() {
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 'n');
    typed(&mut s.app, "http://a");
    press(&mut s.app, KeyCode::Esc);
    settle(&mut s.app);
    assert!(s.app.plugin_acts.form.is_none() && s.app.plugin.is_some());
    assert_eq!(s.fake.count(), 1, "nothing ran");
    assert!(s.app.status.as_ref().is_some_and(|m| m.contains("쓴 글")));
    // no file has it
    let mut files = vec![s.cfg.path().to_path_buf()];
    while let Some(at) = files.pop() {
        if at.is_dir() {
            files.extend(fs::read_dir(&at).unwrap().map(|e| e.unwrap().path()));
        } else {
            let text = fs::read(&at).unwrap();
            assert!(!String::from_utf8_lossy(&text).contains("http://a"));
        }
    }
    advance(5000);
    key_(&mut s.app, 'n');
    assert!(screen(&mut s.app).contains("http://a"));
    // the other action has its own
    press(&mut s.app, KeyCode::Esc);
    advance(5000);
    key_(&mut s.app, 's');
    assert!(!screen(&mut s.app).contains("http://a"));
}

/// A command may repeat what it was given (a token in a header): it is on the
/// screen, and the failure log says only which action it was.
#[test]
fn the_reason_of_a_command_that_got_answers_is_not_written_down() {
    for key in ['n', 's'] {
        let mut s = table_of(REQUEST, "");
        s.app.settings.failure_log = true;
        key_(&mut s.app, key);
        typed(&mut s.app, "http://a");
        s.fake.say(Err("curl: SECRET-1 not taken"));
        enter_later(&mut s.app);
        enter_later(&mut s.app);
        if key == 's' {
            yes(&mut s.app);
        }
        assert!(screen(&mut s.app).contains("SECRET-1"), "{key}");
        assert!(s.app.flush_failure_log(Duration::from_secs(30)));
        let log = fs::read_to_string(crate::failure_log::file(s.cfg.path())).unwrap();
        // (the list is read again after `s` and fails too: nothing was given
        // to that command)
        let (of_actions, _): (Vec<_>, Vec<_>) =
            log.lines().partition(|l| l.contains("플러그인 동작 실패"));
        assert_eq!(of_actions.len(), 1, "{log}");
        assert!(!of_actions[0].contains("SECRET-1"), "{log}");
        // nor is it printed as hdir quits, where a file may take it
        let mut out = Vec::new();
        s.app.quit_jobs(Duration::from_secs(1), &mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.contains("플러그인 동작 실패"), key == 's', "{out}");
        assert!(!out.contains("SECRET-1"), "{out}");
    }
}

/// The window has gone to the table of another plugin meanwhile: the form
/// would stand over that one.
#[test]
fn the_form_does_not_come_back_over_the_table_of_another_plugin() {
    for late in [false, true] {
        let mut s = table_of(REQUEST, "");
        allowed(s.cfg.path(), "other", PODS);
        key_(&mut s.app, 'n');
        typed(&mut s.app, "htp://a");
        s.fake.say(Err("틀림"));
        advance(5000);
        press(&mut s.app, KeyCode::Enter);
        advance(5000);
        press(&mut s.app, KeyCode::Enter);
        let go = |s: &mut Setup| {
            let dir = s.cfg.path().join("plugins").join("other");
            s.app.plugin.as_mut().unwrap().show(dir);
        };
        if late {
            // it waits for its turn already
            let other = crate::dialog::Dialog::confirm("다른 창", vec![]);
            s.app.dialog = Some((other, PendingAction::Notice));
            settle(&mut s.app);
            go(&mut s);
            s.app.dialog = None;
        } else {
            go(&mut s);
        }
        settle(&mut s.app);
        assert!(s.app.plugin_acts.form.is_none(), "{late}");
        // that it failed is said all the same
        assert!(screen(&mut s.app).contains("플러그인 동작 실패"), "{late}");
    }
}

#[test]
fn a_form_that_is_open_is_not_replaced_and_its_table_is_not_read_again() {
    let toml = REQUEST.replace(
        "[[actions]]\nkey = \"n\"",
        "refresh_secs = 2\n[[actions]]\nkey = \"n\"",
    );
    let mut s = table_of(&toml, "");
    let time_goes_on = |s: &mut Setup| {
        advance(5000);
        s.app.note_input();
        settle(&mut s.app);
        settle(&mut s.app);
    };
    // (with nothing in the way it is read again)
    time_goes_on(&mut s);
    assert_eq!(s.fake.count(), 2);
    key_(&mut s.app, 'n');
    typed(&mut s.app, "http://a");
    for _ in 0..3 {
        time_goes_on(&mut s);
    }
    assert_eq!(s.fake.count(), 2);
    let open = s.app.plugin_acts.form.take().unwrap();
    let super::super::plugin_form_glue::For::Action(pending) = &open.of else {
        panic!("not the form of an action")
    };
    let pending = (**pending).clone();
    s.app.plugin_acts.form = Some(open);
    let began = s.app.plugin_form_began();
    advance(5000);
    s.app.open_plugin_form(pending, Some("다른 이유".into()));
    assert_eq!(s.app.plugin_form_began(), began);
    let open = s.app.plugin_acts.form.as_ref().unwrap();
    assert!(open.form.error.is_none());
}

/// The form that comes back waits for its turn, and does not come to a window
/// that has gone.
#[test]
fn the_form_that_comes_back_waits_and_goes_with_its_window() {
    for gone in [false, true] {
        let mut s = table_of(REQUEST, "");
        key_(&mut s.app, 'n');
        typed(&mut s.app, "htp://a");
        s.fake.say(Err("틀림"));
        advance(5000);
        press(&mut s.app, KeyCode::Enter);
        advance(5000);
        press(&mut s.app, KeyCode::Enter);
        // something else has the keys when the answer comes
        let other = crate::dialog::Dialog::confirm("다른 창", vec![]);
        s.app.dialog = Some((other, PendingAction::Notice));
        settle(&mut s.app);
        assert!(s.app.plugin_acts.form.is_none());
        s.app.dialog = None;
        if gone {
            s.app.plugin = None;
        }
        s.app.tick();
        assert_eq!(s.app.plugin_acts.form.is_some(), !gone);
    }
}

/// The reason stands in the form, with the text that is to be corrected.
#[test]
fn a_command_that_refuses_what_was_typed_opens_the_form_again() {
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 'n');
    typed(&mut s.app, "htp://a");
    s.fake.say(Err("주소: 틀림"));
    enter_later(&mut s.app);
    enter_later(&mut s.app);
    let shown = screen(&mut s.app);
    assert!(
        shown.contains("htp://a") && shown.contains("주소: 틀림"),
        "{shown}"
    );
    assert!(s.app.fail_box.is_empty(), "no second box over it");
    let ran = s.fake.count();
    // the reason goes with the next letter
    typed(&mut s.app, "x");
    assert!(!screen(&mut s.app).contains("주소: 틀림"));
    // Enters that were pressed too often do not send it again
    for _ in 0..3 {
        press(&mut s.app, KeyCode::Enter);
        settle(&mut s.app);
    }
    assert_eq!(s.fake.count(), ran);
    // what changes something says it in a box, as ever
    press(&mut s.app, KeyCode::Esc);
    advance(5000);
    key_(&mut s.app, 's');
    enter_later(&mut s.app);
    enter_later(&mut s.app);
    yes(&mut s.app);
    assert!(s.app.plugin_acts.form.is_none() && !s.app.fail_box.is_empty());
}

/// A command that changes something is still shown first, with what was
/// filled in.
#[test]
fn the_question_after_the_form_shows_the_answers() {
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 's');
    typed(&mut s.app, "한글 메모");
    enter_later(&mut s.app);
    enter_later(&mut s.app);
    let message = asked(&s.app).join("\n");
    assert!(message.contains("입력: 메모 한글 메모"), "{message}");
    assert_eq!(s.fake.count(), 1);
    yes(&mut s.app);
    assert_eq!(ran(&s.fake).iter().filter(|a| a[..] == ["save"]).count(), 1);
}

#[test]
fn a_pasted_end_of_line_does_not_send() {
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 'n');
    pasted(&mut s.app, "http://a\r\r\r");
    settle(&mut s.app);
    assert_eq!(s.fake.count(), 1);
    // lines and tabs of a pasted text are text
    advance(1000);
    press(&mut s.app, KeyCode::Tab);
    pasted(&mut s.app, "{\r\t\"a\": 1\r}\r");
    advance(1000);
    press(&mut s.app, KeyCode::Tab);
    enter_later(&mut s.app);
    let answers: Vec<String> = given(&s.fake).into_iter().map(|(_, a)| a).collect();
    assert_eq!(answers, ["GET", "http://a", "{\n    \"a\": 1\n}\n"]);
}

/// The terminal hands it over whole, and the window has it from the clipboard.
#[test]
fn a_whole_paste_goes_into_the_field_and_a_late_one_into_no_other_form() {
    let mut s = table_of(REQUEST, "");
    assert!(!s.app.wants_paste());
    key_(&mut s.app, 'n');
    assert!(s.app.wants_paste() && s.app.takes_clipboard());
    s.app.handle_event(Event::Paste("http://a\n".into()));
    let url = |app: &App| app.plugin_acts.form.as_ref().unwrap().form.answers()[1].clone();
    assert_eq!(url(&s.app), "http://a");
    assert!(s.app.take_replay().is_empty(), "nothing is left to be keys");
    s.app.clip_reader = Arc::new(|| Ok("/b".into()));
    assert!(s.app.paste_from_clipboard());
    tick_until(&mut s.app, "the clipboard", |a| url(a) == "http://a/b");
    // asked for in this form, there when it is another
    let (let_go, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    s.app.clip_reader = Arc::new(move || {
        let _ = wait.lock().unwrap().recv();
        Ok("LATE".into())
    });
    assert!(s.app.paste_from_clipboard());
    press(&mut s.app, KeyCode::Esc);
    advance(5000);
    key_(&mut s.app, 'n');
    let_go.send(()).unwrap();
    tick_until(&mut s.app, "the clipboard", |a| a.clip_read.is_none());
    assert_eq!(url(&s.app), "http://a/b");
}

/// As a terminal without bracketed paste gives it: keys, all at once.
fn pasted(app: &mut App, text: &str) {
    app.burst = true;
    for event in crate::dropin::keys(text) {
        app.handle_event(event);
    }
    app.burst = false;
}

#[test]
fn while_the_form_is_open_the_keys_are_text() {
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 'n');
    assert!(s.app.takes_text() && s.app.typing_text() && s.app.tool_busy());
    assert!(!s.app.tool_has_the_keys());
    assert_eq!(s.app.leader_view(), None);
    assert_eq!(s.app.dispatch_context(), None);
    press(&mut s.app, KeyCode::Char('\\'));
    assert!(s.app.leader.is_none());
}

#[test]
fn a_form_goes_with_its_window() {
    let mut s = table_of(REQUEST, "");
    key_(&mut s.app, 'n');
    s.app.plugin = None;
    s.app.tick();
    assert!(s.app.plugin_acts.form.is_none());
    assert!(
        s.app
            .status
            .as_ref()
            .is_some_and(|m| m.contains("실행하지 않음"))
    );
}
