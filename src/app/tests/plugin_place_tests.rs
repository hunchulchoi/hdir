//! HDIR-485: places to go into and files of the panel. The runner is a fake
//! that answers by the place it is asked about; nothing is started.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::job_window::{advance, fake_mono, tick_until};
use super::plugin_tests::allowed;
use super::*;
use crate::clipboard::{ClipRunner, OsCommand, Platform};
use crate::plugin::run::{Command, Runner};
use crate::preview_hook::{Captured, Failed, RunError};

pub(super) const STORE: &str = r#"api = 1
title = "저장소"
places = true
format = "json"
list = ["./list.sh", "ls", "{at}"]
columns = ["이름", "크기"]
[[actions]]
key = "u"
title = "올리기"
run = ["./list.sh", "put", "--", "{at}", "{files}"]
show = "quiet"
[[actions]]
key = "w"
title = "받기"
run = ["./list.sh", "get", "--", "{at}{id}"]
show = "quiet"
ask = false
"#;

fn rows(ids: &[&str]) -> String {
    let rows: Vec<String> = ids
        .iter()
        .map(|id| format!(r#"{{"id":"{id}","cells":["{id}","1"]}}"#))
        .collect();
    format!(r#"{{"rows":[{}]}}"#, rows.join(","))
}

/// Lists by the place; everything else ends well and says nothing.
#[derive(Default)]
pub(super) struct Tree {
    places: Mutex<HashMap<String, Result<String, String>>>,
    ran: Mutex<Vec<Vec<String>>>,
    /// A read of one of these waits until it is taken out, or cancelled.
    pub(super) held: Mutex<HashSet<String>>,
    /// Whatever is no list fails.
    fails: AtomicBool,
    cancelled: Mutex<Vec<String>>,
    answered: Mutex<Vec<String>>,
}

impl Tree {
    pub(super) fn set(&self, at: &str, ids: &[&str]) {
        let mut all = self.places.lock().unwrap();
        all.insert(at.into(), Ok(rows(ids)));
    }

    fn ran(&self) -> Vec<Vec<String>> {
        self.ran.lock().unwrap().clone()
    }

    /// The places listed, in order.
    pub(super) fn read(&self) -> Vec<String> {
        let ran = self.ran();
        let lists = ran.iter().filter(|a| a.first().is_some_and(|w| w == "ls"));
        lists.map(|a| a[1].clone()).collect()
    }

    pub(super) fn actions(&self) -> Vec<Vec<String>> {
        let ran = self.ran().into_iter();
        ran.filter(|a| a.first().is_some_and(|w| w != "ls"))
            .collect()
    }
}

impl Runner for Tree {
    fn run(&self, command: &Command, cancel: &AtomicBool) -> Result<Captured, Failed> {
        let words = command.argv.iter().skip(1);
        let words: Vec<String> = words.map(|w| w.to_string_lossy().into_owned()).collect();
        self.ran.lock().unwrap().push(words.clone());
        let mut answer = match self.fails.load(Ordering::SeqCst) {
            true => Err("forbidden".to_string()),
            false => Ok(String::new()),
        };
        if words.first().is_some_and(|w| w == "ls") {
            let at = words[1].clone();
            let end = Instant::now() + Duration::from_secs(20);
            while self.held.lock().unwrap().contains(&at) && Instant::now() < end {
                if cancel.load(Ordering::SeqCst) {
                    self.cancelled.lock().unwrap().push(at.clone());
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let all = self.places.lock().unwrap();
            answer = all.get(&at).cloned().unwrap_or_else(|| Ok(rows(&[])));
            self.answered.lock().unwrap().push(at);
        }
        match answer {
            Ok(text) => Ok(Captured {
                bytes: text.into_bytes(),
                truncated: false,
            }),
            Err(line) => Err(Failed {
                error: RunError::Exit(Some(1)),
                stderr: Some(line),
            }),
        }
    }
}

pub(super) struct Setup {
    files: TempDir,
    cfg: TempDir,
    pub(super) tree: Arc<Tree>,
    pub(super) app: App,
}

/// Windows has no name with a quote.
const ODD: &str = if cfg!(windows) { "c&.txt" } else { "c\".txt" };

pub(super) fn settle(app: &mut App) {
    tick_until(app, "the plugin window", |a| !a.plugin_busy());
    app.tick();
}

pub(super) fn setup_with(toml: &str) -> Setup {
    let files = tempfile::tempdir().unwrap();
    for name in ["a b.txt", "한글 '.txt", ODD, "d.txt", "e.txt"] {
        fs::write(files.path().join(name), "x").unwrap();
    }
    let cfg = tempfile::tempdir().unwrap();
    allowed(cfg.path(), "store", toml);
    let tree = Arc::new(Tree::default());
    tree.set("", &["a.txt", "bkt/", "logs/", "z"]);
    tree.set("bkt/", &["in-bkt", "deep/"]);
    tree.set("bkt/deep/", &["leaf"]);
    let mut app = App::new(files.path().to_path_buf(), files.path().to_path_buf());
    app.config_dir = Some(cfg.path().to_path_buf());
    app.plugin_runner = Some(tree.clone());
    app.mono = fake_mono;
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    app.note_input();
    let _ = draw_text(&mut app, 80, 24);
    for c in ['\\', 'x', '+'] {
        press(&mut app, KeyCode::Char(c));
    }
    settle(&mut app);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    Setup {
        files,
        cfg,
        tree,
        app,
    }
}

pub(super) fn store() -> Setup {
    setup_with(STORE)
}

pub(super) fn hit(app: &mut App, code: KeyCode) {
    press(app, code);
    settle(app);
}

pub(super) fn screen(app: &mut App) -> String {
    draw_text(app, 80, 24)
}

pub(super) fn selected(app: &App) -> Option<String> {
    app.plugin.as_ref()?.selected_id().map(String::from)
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

fn asked(app: &App) -> String {
    format!("{:?}", app.dialog.as_ref().expect("asked").0)
}

/// From the top to the row `bkt/`, and in.
fn into_bkt(s: &mut Setup) {
    hit(&mut s.app, KeyCode::Down);
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    hit(&mut s.app, KeyCode::Enter);
}

/// The cursor of the file panel on `name`.
fn on(app: &mut App, name: &str) {
    let panel = &mut app.panels[0];
    panel.cursor = panel.entries.iter().position(|e| e.name == name).unwrap();
}

fn mark(app: &mut App, names: &[&str]) {
    let panel = &mut app.panels[0];
    panel.selected = names.iter().map(Into::into).collect();
}

#[test]
fn enter_on_a_place_goes_in_and_reads_there() {
    let mut s = store();
    into_bkt(&mut s);
    assert_eq!(s.tree.read(), ["", "bkt/"]);
    let text = screen(&mut s.app);
    assert!(
        text.contains("in-bkt") && !text.contains("a.txt ·"),
        "{text}"
    );
    assert!(text.contains("저장소 · bkt/ · 2"), "{text}");
    assert!(s.app.dialog.is_none() && s.tree.actions().is_empty());
    hit(&mut s.app, KeyCode::Down);
    hit(&mut s.app, KeyCode::Enter);
    assert_eq!(s.tree.read(), ["", "bkt/", "bkt/deep/"]);
}

#[test]
fn a_row_with_a_slash_is_no_place_without_places() {
    let toml = STORE
        .replace("places = true\n", "")
        .replace("\"{at}\"", "\"x\"");
    let toml = toml.replace("{at}{id}", "{id}");
    let mut s = setup_with(&toml);
    s.tree.set("x", &["bkt/"]);
    hit(&mut s.app, KeyCode::Char('r'));
    hit(&mut s.app, KeyCode::Enter);
    assert_eq!(s.tree.read(), ["x", "x"]);
    assert!(screen(&mut s.app).contains("올리기"));
}

#[test]
fn the_key_of_an_action_is_heard_on_a_place_too() {
    let mut s = store();
    hit(&mut s.app, KeyCode::Down);
    hit(&mut s.app, KeyCode::Char('w'));
    assert_eq!(s.tree.actions(), [["get", "--", "bkt/"]]);
}

#[test]
fn up_brings_the_listing_back_at_once_and_reads_it_again() {
    let mut s = store();
    // filtered to the two places, turned round, the cursor on the second
    for c in ['=', '/', '/'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    press(&mut s.app, KeyCode::Enter);
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    hit(&mut s.app, KeyCode::Enter);
    let text = screen(&mut s.app);
    assert!(text.contains("in-bkt") && !text.contains("/·"), "{text}");
    // no filter and no turning there
    assert_eq!(selected(&s.app).as_deref(), Some("in-bkt"));
    s.tree.held.lock().unwrap().insert(String::new());
    press(&mut s.app, KeyCode::Esc);
    // before the reading again has ended
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    let text = screen(&mut s.app);
    assert!(text.contains("2/4 · /"), "{text}");
    assert!(text.contains("logs/") && !text.contains("a.txt"), "{text}");
    s.tree.set("", &["new/", "bkt/", "logs/"]);
    s.tree.held.lock().unwrap().clear();
    settle(&mut s.app);
    assert_eq!(s.tree.read(), ["", "bkt/", ""]);
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    let text = screen(&mut s.app);
    assert!(text.find("logs/") < text.find("new/"), "{text}");
}

#[test]
fn esc_clears_the_filter_first_and_at_the_top_leaves_the_table() {
    let mut s = store();
    into_bkt(&mut s);
    for c in ['/', 'i'] {
        press(&mut s.app, KeyCode::Char(c));
    }
    press(&mut s.app, KeyCode::Enter);
    hit(&mut s.app, KeyCode::Esc);
    assert!(screen(&mut s.app).contains("deep/"));
    assert_eq!(s.tree.read(), ["", "bkt/"]);
    hit(&mut s.app, KeyCode::Esc);
    assert_eq!(s.tree.read(), ["", "bkt/", ""]);
    // the list of plugins
    hit(&mut s.app, KeyCode::Esc);
    assert!(s.app.plugin.as_ref().is_some_and(|p| p.title().is_none()));
}

#[test]
fn the_parent_key_goes_up_one_step_and_nothing_at_the_top() {
    let mut s = store();
    hit(&mut s.app, KeyCode::Backspace);
    assert!(s.app.plugin.as_ref().is_some_and(|p| p.title().is_some()));
    assert_eq!(s.tree.read(), [""]);
    into_bkt(&mut s);
    hit(&mut s.app, KeyCode::Down);
    hit(&mut s.app, KeyCode::Enter);
    hit(&mut s.app, KeyCode::Backspace);
    assert_eq!(selected(&s.app).as_deref(), Some("deep/"));
    s.app.settings.keymap = crate::keymap::Keymap::preset("vim").unwrap();
    hit(&mut s.app, KeyCode::Char('h'));
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    hit(&mut s.app, KeyCode::Char('h'));
    assert!(s.app.status.is_none(), "{:?}", s.app.status);
    assert_eq!(s.tree.read(), ["", "bkt/", "bkt/deep/", "bkt/", ""]);
}

#[test]
fn a_late_reply_of_the_place_left_does_not_land() {
    let mut s = store();
    s.tree.held.lock().unwrap().insert("bkt/".into());
    press(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Enter);
    tick_until(&mut s.app, "the read of the place", |_| {
        s.tree.read().len() == 2
    });
    let text = screen(&mut s.app);
    assert!(text.contains("읽는 중…"), "{text}");
    assert!(!text.contains("a.txt"), "{text}");
    press(&mut s.app, KeyCode::Esc);
    settle(&mut s.app);
    tick_until(&mut s.app, "the end of the read left", |_| {
        s.tree.answered.lock().unwrap().iter().any(|a| a == "bkt/")
    });
    settle(&mut s.app);
    assert_eq!(*s.tree.cancelled.lock().unwrap(), ["bkt/"]);
    let text = screen(&mut s.app);
    assert!(text.contains("logs/") && !text.contains("in-bkt"), "{text}");
}

#[test]
fn a_failed_read_shows_why_in_the_place_and_is_logged_once_there() {
    let mut s = store();
    for at in ["bkt/", "logs/"] {
        let mut all = s.tree.places.lock().unwrap();
        all.insert(at.into(), Err("forbidden".into()));
    }
    into_bkt(&mut s);
    assert!(screen(&mut s.app).contains("forbidden"));
    hit(&mut s.app, KeyCode::Char('r'));
    hit(&mut s.app, KeyCode::Esc);
    assert!(!screen(&mut s.app).contains("forbidden"));
    hit(&mut s.app, KeyCode::Enter);
    hit(&mut s.app, KeyCode::Esc);
    hit(&mut s.app, KeyCode::Down);
    hit(&mut s.app, KeyCode::Enter);
    assert!(screen(&mut s.app).contains("forbidden"));
    assert!(s.app.flush_failure_log(Duration::from_secs(10)));
    let log = crate::failure_log::read(s.cfg.path());
    assert_eq!(log.len(), 2, "{log:?}");
}

#[test]
fn a_held_enter_goes_into_one_place_only() {
    let mut s = store();
    s.tree.set("", &["bkt/"]);
    s.tree.set("bkt/", &["deep/"]);
    hit(&mut s.app, KeyCode::Char('r'));
    s.app.ask_guard = Duration::from_millis(700);
    hit(&mut s.app, KeyCode::Enter);
    for _ in 0..5 {
        advance(30);
        hit(&mut s.app, KeyCode::Enter);
    }
    assert_eq!(s.tree.read(), ["", "", "bkt/"]);
    // let go, and pressed anew
    advance(2000);
    hit(&mut s.app, KeyCode::Enter);
    assert_eq!(s.tree.read().last().map(String::as_str), Some("bkt/deep/"));
}

#[test]
fn a_place_too_long_is_not_gone_into() {
    let mut s = store();
    let long = format!("{}/", "a".repeat(4096));
    s.tree.set("", &[&long]);
    hit(&mut s.app, KeyCode::Char('r'));
    hit(&mut s.app, KeyCode::Enter);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("4096"), "{said}");
    assert_eq!(s.tree.read(), ["", ""]);
}

#[test]
fn the_first_question_and_a_no_work_in_a_place() {
    let mut s = store();
    into_bkt(&mut s);
    let script = s.cfg.path().join("plugins/store/list.sh");
    fs::write(&script, "# 2\n").unwrap();
    hit(&mut s.app, KeyCode::Char('r'));
    asked(&s.app);
    wait_guard(&mut s.app);
    hit(&mut s.app, KeyCode::Enter);
    assert!(screen(&mut s.app).contains("허락하지 않아"));
    // going up asks nothing and reads nothing
    let read = s.tree.read().len();
    hit(&mut s.app, KeyCode::Esc);
    assert!(s.app.dialog.is_none());
    hit(&mut s.app, KeyCode::Enter);
    assert!(s.app.dialog.is_none());
    assert_eq!(s.tree.read().len(), read);
    hit(&mut s.app, KeyCode::Char('r'));
    yes(&mut s.app);
    assert_eq!(s.tree.read().last().map(String::as_str), Some("bkt/"));
}

#[test]
fn refresh_secs_reads_the_place_one_is_in() {
    let mut s = setup_with(&STORE.replace("columns", "refresh_secs = 2\ncolumns"));
    into_bkt(&mut s);
    advance(2100);
    settle(&mut s.app);
    settle(&mut s.app);
    assert_eq!(s.tree.read(), ["", "bkt/", "bkt/"]);
}

#[test]
fn places_turned_off_while_inside_goes_back_to_the_top() {
    let mut s = store();
    into_bkt(&mut s);
    let off = STORE
        .replace("places = true\n", "")
        .replace("\"{at}\"", "\"\"");
    let off = off.replace("{at}{id}", "{id}");
    allowed(s.cfg.path(), "store", &off);
    hit(&mut s.app, KeyCode::Char('r'));
    let text = screen(&mut s.app);
    assert!(text.contains("logs/") && !text.contains("bkt/ ·"), "{text}");
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    hit(&mut s.app, KeyCode::Esc);
    assert!(s.app.plugin.as_ref().is_some_and(|p| p.title().is_none()));
}

#[test]
fn the_title_keeps_the_end_of_a_long_place() {
    let mut s = store();
    let long = format!("{}-끝/", "p".repeat(100));
    s.tree.set("", &[&long]);
    hit(&mut s.app, KeyCode::Char('r'));
    hit(&mut s.app, KeyCode::Enter);
    let text = screen(&mut s.app);
    assert!(
        text.contains("저장소 · …") && text.contains("-끝/"),
        "{text}"
    );
}

#[test]
fn the_hint_says_that_enter_goes_into_a_place() {
    let mut s = store();
    assert!(!screen(&mut s.app).contains("들어가기"));
    hit(&mut s.app, KeyCode::Down);
    assert!(screen(&mut s.app).contains("Enter 들어가기"));
}

#[derive(Default)]
pub(super) struct Clip(pub(super) Mutex<Vec<String>>);

impl ClipRunner for Clip {
    fn run(&self, _: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        let text = String::from_utf8_lossy(&stdin).into_owned();
        self.0.lock().unwrap().push(text);
        Ok(())
    }
}

#[test]
fn y_copies_copy_or_else_the_place_and_the_id() {
    let mut s = store();
    let text = r#"{"rows":[{"id":"plain"},{"id":"own","copy":"s3://b/o\u200bwn"}]}"#;
    let mut all = s.tree.places.lock().unwrap();
    all.insert("bkt/".into(), Ok(text.into()));
    drop(all);
    into_bkt(&mut s);
    let clip = Arc::new(Clip::default());
    s.app.clip_runner = clip.clone();
    s.app.clip_env.os = crate::clipboard::os_commands(Platform::Mac, false, false, |_| true);
    for n in 1..=2 {
        press(&mut s.app, KeyCode::Char('y'));
        tick_until(&mut s.app, "the clipboard", |a| {
            !a.clip_busy.load(Ordering::SeqCst) && clip.0.lock().unwrap().len() == n
        });
        press(&mut s.app, KeyCode::Down);
    }
    let copied = clip.0.lock().unwrap().clone();
    assert_eq!(copied, ["bkt/plain", "s3://b/o\u{200b}wn"]);
    // what cannot be seen is said
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("s3://b/o\\u{200b}wn"), "{said}");
}

#[test]
fn an_upload_works_in_an_empty_place_and_takes_the_marked_files() {
    let mut s = store();
    s.tree.set("bkt/", &[]);
    into_bkt(&mut s);
    mark(&mut s.app, &["a b.txt", "한글 '.txt"]);
    hit(&mut s.app, KeyCode::Char('u'));
    let text = asked(&s.app);
    assert!(text.contains("a b.txt"), "{text}");
    // marked after the question opened
    mark(&mut s.app, &["d.txt"]);
    yes(&mut s.app);
    let dir = s.app.panels[0].cwd.clone();
    let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
    assert_eq!(
        s.tree.actions(),
        [[
            "put".to_string(),
            "--".into(),
            "bkt/".into(),
            at("a b.txt"),
            at("한글 '.txt")
        ]]
    );
}

#[test]
fn with_nothing_marked_the_entry_under_the_cursor_goes() {
    let mut s = store();
    on(&mut s.app, ODD);
    hit(&mut s.app, KeyCode::Char('u'));
    yes(&mut s.app);
    let all = s.tree.actions();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].len(), 4, "{all:?}");
    assert!(all[0][3].ends_with(ODD), "{all:?}");
}

#[test]
fn with_no_file_chosen_or_too_many_nothing_is_asked() {
    let mut s = store();
    on(&mut s.app, "..");
    hit(&mut s.app, KeyCode::Char('u'));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("고른 파일이 없어"), "{said}");
    s.app.panels[0].selected = (0..1001).map(|i| format!("f{i}").into()).collect();
    hit(&mut s.app, KeyCode::Char('u'));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("1001"), "{said}");
    assert!(s.app.dialog.is_none() && s.tree.actions().is_empty());
}

#[test]
fn no_files_are_taken_from_a_panel_plugins_cannot_be_opened_on() {
    let mut s = store();
    let arch = Arc::new(crate::archive_io::ArchiveSession::new(
        s.files.path().join("a.zip"),
        crate::archive::Kind::Zip,
    ));
    s.app.panels[0].location = crate::vfs::Location::Archive(arch);
    on(&mut s.app, "d.txt");
    hit(&mut s.app, KeyCode::Char('u'));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("압축 파일 안에서는"), "{said}");
    assert!(s.app.dialog.is_none() && s.tree.actions().is_empty());
}

#[test]
fn many_files_are_drawn_as_their_number_with_the_first_names() {
    let mut s = store();
    mark(&mut s.app, &["a b.txt", ODD, "d.txt", "e.txt"]);
    hit(&mut s.app, KeyCode::Char('u'));
    let text = asked(&s.app);
    assert!(text.contains("put -- \\\"\\\" <파일 4개>"), "{text}");
    let odd = format!("{ODD:?}");
    let names = format!("파일: a b.txt, {}, d.txt, e.txt", odd.trim_matches('"'));
    assert!(text.contains(&names), "{names} {text}");
    // where they are, too: `folder` is the plugin's
    let dir = s.app.panels[0].cwd.to_string_lossy().into_owned();
    let dir = format!("{:?}", format!("파일의 폴더: {dir}"));
    assert!(text.contains(&dir), "{dir} {text}");
    yes(&mut s.app);
    // what runs is the whole command
    assert_eq!(s.tree.actions()[0].len(), 7);
}

#[test]
fn an_action_with_no_row_needs_none() {
    let mut s = store();
    s.tree.set("bkt/", &[]);
    into_bkt(&mut s);
    on(&mut s.app, "d.txt");
    hit(&mut s.app, KeyCode::Enter);
    let text = screen(&mut s.app);
    assert!(text.contains("올리기") && !text.contains("받기"), "{text}");
    hit(&mut s.app, KeyCode::Enter);
    assert!(asked(&s.app).contains("put"));
    hit(&mut s.app, KeyCode::Esc);
    // one that needs a row says so
    hit(&mut s.app, KeyCode::Char('w'));
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("고른 행이 없음"), "{said}");
    assert!(s.tree.actions().is_empty());
}

#[test]
fn a_single_action_runs_on_an_empty_list_only_if_it_needs_no_row() {
    let one = STORE.split("[[actions]]\nkey = \"w\"").next().unwrap();
    let mut s = setup_with(one);
    s.tree.set("", &[]);
    hit(&mut s.app, KeyCode::Char('r'));
    on(&mut s.app, "d.txt");
    hit(&mut s.app, KeyCode::Enter);
    assert!(asked(&s.app).contains("put"));
    let needs = one.replace("\"{at}\", \"{files}\"", "\"{id}\"");
    let mut s = setup_with(&needs);
    s.tree.set("", &[]);
    hit(&mut s.app, KeyCode::Char('r'));
    hit(&mut s.app, KeyCode::Enter);
    let said = s.app.status.clone().unwrap_or_default();
    assert!(said.contains("고른 행이 없음"), "{said}");
    assert!(s.app.dialog.is_none() && s.tree.actions().is_empty());
}

#[test]
fn the_file_panels_are_read_again_after_an_action_cursor_and_marks_kept() {
    for fails in [false, true] {
        let mut s = store();
        mark(&mut s.app, &["d.txt"]);
        on(&mut s.app, "e.txt");
        fs::write(s.files.path().join("new.txt"), "n").unwrap();
        s.tree.fails.store(fails, Ordering::SeqCst);
        // (`get` is not asked about)
        hit(&mut s.app, KeyCode::Char('w'));
        tick_until(&mut s.app, "the panel", |a| {
            a.panels[0].entries.iter().any(|e| e.name == "new.txt")
        });
        let panel = &s.app.panels[0];
        assert_eq!(panel.current().unwrap().name, "e.txt", "{fails}");
        assert!(panel.selected.contains(std::ffi::OsStr::new("d.txt")));
    }
}
