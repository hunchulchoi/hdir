//! HDIR-585: what a plugin's actions leave in the journal. The runner is the
//! test's own: it starts nothing and writes the report a plugin would.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::job_window::{advance, fake_mono, tick_until};
use super::plugin_tests::allowed;
use super::*;
use crate::journal::{self, Entry, FAILED, OK, Op, PARTIAL};
use crate::plugin::run::{Command, Runner};
use crate::preview_hook::{Captured, Failed, RunError};

const TOOL: &str = r#"api = 1
title = "도구"
list = ["./list.sh"]
columns = ["이름"]
[[actions]]
key = "b"
title = "받기"
run = ["./list.sh", "get", "--", "{id}"]
show = "quiet"
ask = false
[[actions]]
key = "l"
title = "보기"
run = ["./list.sh", "see", "--", "{id}"]
show = "view"
[[actions]]
key = "e"
title = "화면"
run = ["./list.sh", "on", "--", "{id}"]
show = "screen"
ask = false
[[actions]]
key = "n"
title = "입력"
run = ["./list.sh", "ask"]
show = "quiet"
ask = false
[[actions.fields]]
name = "token"
label = "값"
"#;

#[derive(Clone, Copy, PartialEq)]
enum Ends {
    Well,
    Exit,
    Timeout,
    UntilCancelled,
    NoProgram,
}

#[derive(Default)]
struct Script {
    /// What is written into the report file.
    report: Mutex<String>,
    /// Files to make while it "runs".
    makes: Mutex<Vec<(PathBuf, String)>>,
    /// Files to rename.
    moves: Mutex<Vec<(PathBuf, PathBuf)>>,
    ends: Mutex<Option<Ends>>,
    /// `HDIR_JOURNAL` of each run: `None` not given.
    told: Mutex<Vec<Option<PathBuf>>>,
    waiting: AtomicBool,
}

impl Runner for Script {
    fn run(&self, c: &Command, cancel: &AtomicBool) -> Result<Captured, Failed> {
        let ok = Ok(Captured {
            bytes: b"stdout-MARK\titem\n".to_vec(),
            truncated: false,
        });
        if c.argv.len() == 1 {
            return Ok(Captured {
                bytes: b"id-MARK\n".to_vec(),
                truncated: false,
            });
        }
        let told = (c.env.iter().rev())
            .find(|(n, _)| n == "HDIR_JOURNAL")
            .and_then(|(_, v)| v.clone())
            .map(PathBuf::from);
        for (path, text) in self.makes.lock().unwrap().iter() {
            fs::write(path, text).unwrap();
        }
        for (from, to) in self.moves.lock().unwrap().iter() {
            fs::rename(from, to).unwrap();
        }
        if let Some(at) = &told {
            fs::write(at, self.report.lock().unwrap().as_bytes()).unwrap();
        }
        self.told.lock().unwrap().push(told);
        let fail = |error| {
            Err(Failed {
                error,
                stderr: Some("stderr-MARK".into()),
            })
        };
        match self.ends.lock().unwrap().unwrap_or(Ends::Well) {
            Ends::Well => ok,
            Ends::Exit => fail(RunError::Exit(Some(3))),
            Ends::Timeout => fail(RunError::Timeout),
            Ends::NoProgram => fail(RunError::Spawn("no".into())),
            Ends::UntilCancelled => {
                self.waiting.store(true, Ordering::SeqCst);
                let from = Instant::now();
                while !cancel.load(Ordering::SeqCst) && from.elapsed().as_secs() < 30 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                fail(RunError::Cancelled)
            }
        }
    }
}

struct Setup {
    files: TempDir,
    cfg: TempDir,
    script: Arc<Script>,
    app: App,
}

fn settle(app: &mut App) {
    tick_until(app, "the plugin window", |a| !a.plugin_busy());
    app.tick();
}

fn setup() -> Setup {
    let files = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    allowed(cfg.path(), "tool", TOOL);
    let script = Arc::new(Script::default());
    // (never the trash of the computer)
    let store = Arc::new(crate::trash::FakeTrash::new());
    let mut app = App::with_trash(files.path().into(), files.path().into(), store);
    app.config_dir = Some(cfg.path().to_path_buf());
    app.plugin_runner = Some(script.clone());
    app.mono = fake_mono;
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    app.note_input();
    let _ = draw_text(&mut app, 100, 30);
    for c in ['\\', 'x', '+'] {
        press(&mut app, KeyCode::Char(c));
    }
    settle(&mut app);
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    Setup {
        files,
        cfg,
        script,
        app,
    }
}

impl Setup {
    fn key(&mut self, c: char) {
        advance(2000);
        press(&mut self.app, KeyCode::Char(c));
        settle(&mut self.app);
        self.app.flush_journal(Duration::from_secs(10));
    }

    /// The records, the oldest first.
    fn records(&self) -> Vec<Entry> {
        self.app.flush_journal(Duration::from_secs(10));
        let now = crate::clock::unix_secs(std::time::SystemTime::now());
        let mut all = journal::read_report(self.cfg.path(), 30, now).entries;
        all.reverse();
        all
    }

    fn raw(&self) -> String {
        String::from_utf8_lossy(&fs::read(journal::file(self.cfg.path())).unwrap()).into_owned()
    }

    fn here(&self, name: &str) -> PathBuf {
        let dir = self.files.path();
        match cfg!(windows) {
            true => dir.join(name),
            false => fs::canonicalize(dir).unwrap().join(name),
        }
    }

    /// The report folders are gone.
    fn gone(&self) {
        for told in self.script.told.lock().unwrap().iter().flatten() {
            assert!(told.is_absolute());
            assert!(
                !told.exists() && !told.parent().unwrap().exists(),
                "{told:?}"
            );
        }
    }

    fn ends(&self, ends: Ends) {
        *self.script.ends.lock().unwrap() = Some(ends);
    }

    fn says(&self, text: &str) {
        *self.script.report.lock().unwrap() = text.to_string();
    }
}

#[test]
fn plugin_journal_every_way_a_run_ends_is_recorded_without_what_it_was_given() {
    for (ends, result, reason) in [
        (Ends::Well, OK, None),
        (Ends::Exit, FAILED, Some("3")),
        (Ends::Timeout, PARTIAL, Some("시간 초과")),
    ] {
        let mut s = setup();
        s.ends(ends);
        s.says("did\tdeleted one thing\n");
        s.key('b');
        let got = s.records();
        assert_eq!(got.len(), 1, "{got:?}");
        let e = &got[0];
        assert_eq!(e.op, Op::Plugin);
        assert_eq!(e.by.as_ref().unwrap().name, "tool");
        assert_eq!(e.items[0].name.shown(), "받기");
        assert_eq!(e.items[0].result, result);
        match reason {
            Some(r) => assert!(e.items[0].reason.as_ref().unwrap().contains(r), "{e:?}"),
            None => assert_eq!(e.items[0].reason, None),
        }
        assert_eq!(e.items[1].name.shown(), "deleted one thing");
        let raw = s.raw();
        for never in ["MARK", "list.sh", "./"] {
            assert!(!raw.contains(never), "{never}: {raw}");
        }
        s.gone();
        assert!(s.script.told.lock().unwrap()[0].is_some());
    }
}

#[test]
fn plugin_journal_a_typed_value_is_not_written() {
    let mut s = setup();
    s.says("did\tused field-MARK here\n");
    advance(2000);
    press(&mut s.app, KeyCode::Char('n'));
    for c in "field-MARK".chars() {
        press(&mut s.app, KeyCode::Char(c));
    }
    advance(2000);
    press(&mut s.app, KeyCode::Enter);
    advance(2000);
    press(&mut s.app, KeyCode::Enter);
    settle(&mut s.app);
    if s.app.dialog.is_some() {
        advance(2000);
        press(&mut s.app, KeyCode::Char('y'));
        advance(2000);
        press(&mut s.app, KeyCode::Enter);
        settle(&mut s.app);
    }
    assert_eq!(s.records().len(), 1, "{:?}", s.app.status);
    assert!(!s.raw().contains("MARK"), "{}", s.raw());
}

#[test]
fn plugin_journal_reading_and_what_did_not_start_leave_nothing() {
    let mut s = setup();
    s.says("did\tx\n");
    s.key('l');
    assert_eq!(s.script.told.lock().unwrap().as_slice(), [None]);
    s.app.viewer = None;
    s.ends(Ends::NoProgram);
    s.key('b');
    assert!(s.records().is_empty(), "{:?}", s.records());
    s.gone();
}

#[test]
fn plugin_journal_off_gives_no_variable_and_no_record() {
    let mut s = setup();
    s.app.settings.journal = false;
    s.says("did\tx\n");
    s.key('b');
    assert_eq!(s.script.told.lock().unwrap().as_slice(), [None]);
    assert!(s.records().is_empty());
}

#[test]
fn plugin_journal_a_made_file_goes_to_the_trash_and_a_changed_one_stays() {
    let mut s = setup();
    let (a, b) = (s.here("a.bin"), s.here("b.bin"));
    *s.script.makes.lock().unwrap() = vec![(a.clone(), "1".into()), (b.clone(), "2".into())];
    s.says(&format!("made\t{}\nmade\t{}\n", a.display(), b.display()));
    s.key('b');
    let got = s.records();
    assert_eq!(
        got.iter().map(|e| e.op).collect::<Vec<_>>(),
        [Op::Plugin, Op::Copy]
    );
    fs::write(&b, "changed").unwrap();
    s.app.plugin = None;
    s.app.panel_action(Action::Journal);
    tick_until(&mut s.app, "the journal", |a| {
        a.journal_win.as_ref().is_some_and(|j| !j.loading())
    });
    // (the newest is the copy, the plugin's own is below)
    press(&mut s.app, KeyCode::Char('u'));
    tick_until(&mut s.app, "the preview", |a| {
        a.journal_preview.is_none() && a.dialog.is_some()
    });
    let shown = draw_text(&mut s.app, 100, 30);
    assert!(shown.contains("2개 중 1개"), "{shown}");
    assert!(!shown.contains("원본"), "{shown}");
    assert!(shown.contains("덮어써서 없어진"), "{shown}");
    advance(2000);
    press(&mut s.app, KeyCode::Left);
    advance(2000);
    press(&mut s.app, KeyCode::Enter);
    let gone = a.clone();
    tick_until(&mut s.app, "the undo", move |a| {
        a.job.is_none() && !gone.exists()
    });
    assert!(!a.exists(), "{:?}", s.app.status);
    assert!(b.exists());
}

#[test]
fn plugin_journal_an_old_file_named_as_made_stays() {
    let mut s = setup();
    let old = s.here("old");
    fs::write(&old, "mine").unwrap();
    std::thread::sleep(Duration::from_millis(2300));
    s.says(&format!("made\t{}\n", old.display()));
    s.key('b');
    let got = s.records();
    assert_eq!(got[1].op, Op::Copy);
    assert_eq!(got[1].items[0].ino, None, "{got:?}");
}

#[test]
fn plugin_journal_a_screen_action_is_recorded_when_it_has_run() {
    for code in [0, 7] {
        let mut s = setup();
        s.says("did\ton the screen\n");
        s.key('e');
        assert!(s.app.has_pending_run(), "{:?}", s.app.status);
        assert!(s.records().is_empty());
        s.app.launcher = Arc::new(Screen(s.script.clone(), code));
        s.app.run_pending(|f| Ok(f()));
        s.app
            .stop_list_readers(Instant::now() + Duration::from_secs(10));
        let got = s.records();
        assert_eq!(got.len(), 1, "{got:?}");
        let e = &got[0];
        assert_eq!(e.items[0].result, if code == 0 { OK } else { FAILED });
        assert_eq!(e.items[1].name.shown(), "on the screen");
        s.gone();
    }
}

/// The terminal: the command "runs" as the script does, and ends with `.1`.
struct Screen(Arc<Script>, i32);

impl crate::launcher::Launcher for Screen {
    fn run(&self, _: &[std::ffi::OsString], _: &Path) -> Result<(), String> {
        panic!("not this way")
    }
    fn spawn_detached(&self, _: &[std::ffi::OsString], _: &Path) -> Result<(), String> {
        panic!("not this way")
    }
    fn wait_key(&self) {}
    fn run_shell_env_without(
        &self,
        _: &[std::ffi::OsString],
        _: &Path,
        env: &[(std::ffi::OsString, std::ffi::OsString)],
        _: &[&str],
    ) -> Result<i32, String> {
        let told = env.iter().find(|(n, _)| n == "HDIR_JOURNAL");
        let told = told.map(|(_, v)| PathBuf::from(v));
        if let Some(at) = &told {
            fs::write(at, self.0.report.lock().unwrap().as_bytes()).unwrap();
        }
        self.0.told.lock().unwrap().push(told);
        Ok(self.1)
    }
}

#[test]
fn plugin_journal_a_stopped_run_is_partly_and_quitting_still_writes_it() {
    let mut s = setup();
    s.ends(Ends::UntilCancelled);
    s.says("did\thalf of it\n");
    advance(2000);
    press(&mut s.app, KeyCode::Char('b'));
    let from = Instant::now();
    while !s.script.waiting.load(Ordering::SeqCst) {
        assert!(from.elapsed().as_secs() < 30);
        std::thread::sleep(Duration::from_millis(2));
    }
    s.app.stop_plugin_action();
    // (nothing is ticked any more)
    s.app
        .stop_list_readers(Instant::now() + Duration::from_secs(10));
    let got = s.records();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].items[0].result, PARTIAL);
    assert_eq!(got[0].items[1].name.shown(), "half of it");
    s.gone();
}

#[test]
fn plugin_journal_a_renaming_move_is_shown_with_its_plugin_and_goes_back() {
    let mut s = setup();
    let to = s.here("to");
    fs::create_dir(&to).unwrap();
    let (was, now) = (s.here("old name"), to.join("new name"));
    fs::write(&was, "1").unwrap();
    let file = fs::File::options().write(true).open(&was).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(90);
    file.set_modified(old).unwrap();
    drop(file);
    *s.script.moves.lock().unwrap() = vec![(was.clone(), now.clone())];
    s.says(&format!("moved\t{}\t{}\n", was.display(), now.display()));
    s.key('b');
    s.app.plugin = None;
    s.app.panel_action(Action::Journal);
    tick_until(&mut s.app, "the journal", |a| {
        a.journal_win.as_ref().is_some_and(|j| !j.loading())
    });
    let shown = draw_text(&mut s.app, 120, 30);
    assert!(shown.contains("플러그인 도구: 받기"), "{shown}");
    assert!(
        shown.contains("이동 도구") && shown.contains("old name"),
        "{shown}"
    );
    press(&mut s.app, KeyCode::Char('u'));
    tick_until(&mut s.app, "the preview", |a| {
        a.journal_preview.is_none() && a.dialog.is_some()
    });
    advance(2000);
    press(&mut s.app, KeyCode::Left);
    advance(2000);
    press(&mut s.app, KeyCode::Enter);
    let back = was.clone();
    tick_until(&mut s.app, "the undo", move |_| back.exists());
    assert!(!now.exists());
}

/// Writing it may take long (here: another hdir has the file), and is not
/// what the user waits for.
#[test]
fn plugin_journal_the_action_has_ended_before_its_record_is_written() {
    let mut s = setup();
    let log = journal::file(s.cfg.path()).parent().unwrap().to_path_buf();
    fs::create_dir_all(&log).unwrap();
    let lock = fs::File::create(log.join("journal.lock")).unwrap();
    lock.lock().unwrap();
    s.says("did\tx\n");
    advance(2000);
    press(&mut s.app, KeyCode::Char('b'));
    tick_until(&mut s.app, "the end of it", |a| !a.plugin_acts.acting());
    // (the writer still waits)
    assert!(!s.app.plugin_acts.noting.is_empty());
    drop(lock);
    settle(&mut s.app);
    assert_eq!(s.records().len(), 1);
}

/// The word that something was written, while the window reads the journal:
/// that read may have begun before.
#[test]
fn plugin_journal_a_record_written_during_a_read_is_read_after_it() {
    let mut s = setup();
    s.app.plugin = None;
    s.app.panel_action(Action::Journal);
    assert!(s.app.journal_win.as_ref().unwrap().loading());
    let (written, noting) = std::sync::mpsc::channel();
    s.app.plugin_acts.noting.push(noting);
    written.send(()).unwrap();
    assert!(!s.app.tick_plugin_noted());
    assert_eq!(s.app.plugin_acts.noting.len(), 1);
    tick_until(&mut s.app, "the next read", |a| {
        a.plugin_acts.noting.is_empty()
    });
}
