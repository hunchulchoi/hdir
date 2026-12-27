//! HDIR-429: a permanent delete that lacked rights offers `sudo`. No test
//! runs sudo: the terminal is a fake, and every path is in a tempdir.

use super::*;
use crate::fs_ops::{OpOutcome, OpReport};
use crate::launcher::Launcher;
use crate::permdel::{FileId, Kind, Record, Target};
use crate::sudo_delete::Denied;
use std::sync::Mutex;

struct Fake {
    log: Mutex<Vec<(Vec<OsString>, PathBuf)>>,
    result: Mutex<Result<i32, String>>,
}

impl Launcher for Fake {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("it uses run_shell_env")
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        unreachable!("sudo owns the terminal")
    }
    fn wait_key(&self) {}
    fn wait_key_after(&self, _: i32) {}
    fn run_shell_env(
        &self,
        argv: &[OsString],
        cwd: &Path,
        _: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        self.log
            .lock()
            .unwrap()
            .push((argv.to_vec(), cwd.to_path_buf()));
        self.result.lock().unwrap().clone()
    }
}

fn setup() -> (TempDir, App, Arc<Fake>) {
    let (t, mut app) = fixture();
    let fake = Arc::new(Fake {
        log: Mutex::new(Vec::new()),
        result: Mutex::new(Ok(0)),
    });
    app.launcher = fake.clone();
    app.sudo_gate = crate::app::sudo_delete_glue::SudoGate {
        windows: false,
        root: false,
        shared: |_| false,
    };
    (t, app, fake)
}

fn target(path: PathBuf) -> Target {
    Target {
        record: Some(Record {
            id: FileId(1, 2),
            parent: path.parent().unwrap().to_path_buf(),
            created: Some(std::time::UNIX_EPOCH),
        }),
        path,
        kind: Kind::File,
        listing_stale: false,
    }
}

/// A report of a delete that lacked rights for `names` in the tempdir.
fn denied(t: &TempDir, names: &[&str]) -> OpReport {
    let mut r = OpReport::failed("");
    r.outcome = OpOutcome::Done;
    r.denied = Some(Box::new(Denied {
        targets: names.iter().map(|n| target(t.path().join(n))).collect(),
        partly: false,
        sudo: true,
        exe: Some(t.path().join("hd ir")),
        shared: false,
    }));
    r
}

fn asked(app: &App) -> Option<(String, Vec<String>, Vec<String>, usize)> {
    match &app.dialog {
        Some((
            Dialog::Choice {
                title,
                message,
                options,
                selected,
                danger: true,
                ..
            },
            PendingAction::SudoDelete { .. },
        )) => Some((title.clone(), message.clone(), options.clone(), *selected)),
        _ => None,
    }
}

fn offer(app: &mut App, report: &OpReport) -> Option<String> {
    let note = app.offer_sudo_delete(report, true);
    app.tick();
    note
}

fn settle() {
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
}

#[cfg(unix)]
fn yes(app: &mut App) {
    press(app, KeyCode::Char('y'));
    settle();
    press(app, KeyCode::Enter);
}

#[test]
fn the_question_names_the_items_and_starts_at_cancel() {
    let (t, mut app, _f) = setup();
    let names = ["a b", "한글", "x\x1by", "d", "e", "f", "g"];
    let mut report = denied(&t, &names);
    report.denied.as_mut().unwrap().partly = true;
    assert_eq!(offer(&mut app, &report), None);
    let (title, message, options, selected) = asked(&app).expect("a question");
    assert_eq!(title, "관리자 권한으로 영구 삭제");
    let path = |n: &str| t.path().join(n).display().to_string();
    assert_eq!(
        message,
        [
            "권한이 없어 지우지 못함: 7개".to_string(),
            "sudo로 지우면 되돌릴 수 없음".to_string(),
            "일부는 이미 지워졌을 수 있음".to_string(),
            path("a b"),
            path("한글"),
            path("x?y"),
            path("d"),
            path("e"),
            "외 2개".to_string(),
        ]
    );
    assert_eq!((options, selected), (vec!["지움".into(), "취소".into()], 1));
}

#[test]
fn neither_a_bare_enter_nor_a_burst_deletes() {
    let (t, mut app, _f) = setup();
    offer(&mut app, &denied(&t, &["a"]));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.pending_monitor.is_none());

    offer(&mut app, &denied(&t, &["a"]));
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    assert!(asked(&app).is_some() && app.pending_monitor.is_none());
    settle();
    app.burst = true;
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    app.burst = false;
    assert!(asked(&app).is_some() && app.pending_monitor.is_none());
}

#[cfg(unix)]
#[test]
fn yes_runs_exactly_this_command_from_the_root_folder() {
    let (t, mut app, fake) = setup();
    let report = denied(&t, &["a b", "-c"]);
    offer(&mut app, &report);
    yes(&mut app);
    app.run_monitor(|go| Ok(go()));
    let d = report.denied.unwrap();
    let want = crate::sudo_delete::argv(d.exe.as_deref().unwrap(), &d.targets).unwrap();
    assert_eq!(*fake.log.lock().unwrap(), [(want, PathBuf::from("/"))]);
    assert_eq!(app.status.as_deref(), Some("sudo로 모두 지움"));
    assert_eq!(app.undo.len(), 1, "Ctrl+Z must not undo something older");
    app.tick();
    assert!(app.dialog.is_none(), "not asked again");
}

#[cfg(unix)]
#[test]
fn a_run_that_failed_says_so_and_is_not_asked_again() {
    let (t, mut app, fake) = setup();
    *fake.result.lock().unwrap() = Ok(i32::from(crate::sudo_delete::SOME_LEFT));
    offer(&mut app, &denied(&t, &["a"]));
    yes(&mut app);
    app.run_monitor(|go| Ok(go()));
    app.tick();
    assert_eq!(app.status.as_deref(), Some("sudo로 모두 지우지는 못함"));
    assert!(matches!(
        app.undo.last(),
        Some(crate::undo::UndoOp::PermanentDelete {
            count: 0,
            partial: 0
        })
    ));
    assert!(app.dialog.is_none() && app.pending_monitor.is_none());
}

#[cfg(unix)]
#[test]
fn when_sudo_ran_nothing_there_is_nothing_to_undo_past() {
    // no password given (sudo's own 1), and refused as a whole
    for code in [1, i32::from(crate::sudo_delete::REFUSED)] {
        let (t, mut app, fake) = setup();
        *fake.result.lock().unwrap() = Ok(code);
        offer(&mut app, &denied(&t, &["a"]));
        yes(&mut app);
        app.run_monitor(|go| Ok(go()));
        let status = app.status.clone().unwrap();
        assert!(status.contains("아무것도 지워지지 않음"), "{status}");
        assert_eq!(app.undo.len(), 0, "{code}");
    }
}

#[cfg(unix)]
#[test]
fn a_second_delete_adds_to_the_question_that_waits() {
    let (t, mut app, _f) = setup();
    assert_eq!(app.offer_sudo_delete(&denied(&t, &["a", "b"]), true), None);
    let mut second = denied(&t, &["b", "c"]);
    second.denied.as_mut().unwrap().partly = true;
    offer(&mut app, &second);
    let Some((_, PendingAction::SudoDelete { targets, .. })) = &app.dialog else {
        panic!("a question")
    };
    let names: Vec<_> = targets
        .iter()
        .map(|x| x.path.file_name().unwrap())
        .collect();
    assert_eq!(names, ["a", "b", "c"]);
    let (_, message, ..) = asked(&app).unwrap();
    assert!(message.iter().any(|l| l.contains("일부는")), "{message:?}");
}

#[cfg(unix)]
#[test]
fn what_root_may_not_be_asked_for_is_only_said() {
    let (t, mut app, _f) = setup();
    let mut report = denied(&t, &["a"]);
    report.denied.as_mut().unwrap().shared = true;
    let note = offer(&mut app, &report).unwrap();
    assert!(note.contains("다른 사용자"), "{note}");
    assert!(app.dialog.is_none());

    // a disk without creation times: that item is left out, the others stay
    let mut report = denied(&t, &["a", "b"]);
    let targets = &mut report.denied.as_mut().unwrap().targets;
    targets[0].record.as_mut().unwrap().created = None;
    assert_eq!(offer(&mut app, &report), None);
    let (_, message, ..) = asked(&app).unwrap();
    assert!(message[0].contains("1개"), "{message:?}");
    app.dialog = None;
    report.denied.as_mut().unwrap().targets.truncate(1);
    let note = offer(&mut app, &report).unwrap();
    assert!(note.contains("만든 시각"), "{note}");
    assert!(app.dialog.is_none());
}

#[cfg(unix)]
#[test]
fn the_program_is_looked_at_again_when_yes_is_chosen() {
    let (t, mut app, fake) = setup();
    offer(&mut app, &denied(&t, &["a"]));
    app.sudo_gate.shared = |_| true;
    yes(&mut app);
    assert!(app.pending_monitor.is_none() && fake.log.lock().unwrap().is_empty());
    assert!(app.status.as_deref().unwrap().contains("다른 사용자"));
}

#[cfg(unix)]
#[test]
fn what_failed_is_read_before_the_question() {
    let (t, mut app, _f) = setup();
    let says = |app: &mut App, names: &[&str], change: &dyn Fn(&mut OpReport)| {
        app.sudo_delete_ask = None;
        let mut report = denied(&t, names);
        report.warnings = names.iter().map(|n| format!("{n}: no")).collect();
        change(&mut report);
        assert_eq!(app.offer_sudo_delete(&report, true), None);
        app.sudo_question_tells(&report)
    };
    assert!(says(&mut app, &["a", "b"], &|_| {}));
    let more = |r: &mut OpReport| r.warnings.push("c: another reason".into());
    assert!(!says(&mut app, &["a"], &more));
    // (a folder that began to go is said in the question)
    let partly = |r: &mut OpReport| r.denied.as_mut().unwrap().partly = true;
    assert!(says(&mut app, &["a"], &partly));
    assert!(!says(&mut app, &["1", "2", "3", "4", "5", "6"], &|_| {}));

    // with a window about the failure the question waits until it is closed
    app.tell_failure(crate::fail_box::Failure::new("t", "s", vec![]));
    app.tick();
    assert!(app.dialog.is_none() && app.sudo_delete_ask.is_some());
    draw_text(&mut app, 100, 30);
    settle();
    press(&mut app, KeyCode::Esc);
    assert!(app.fail_box.is_empty());
    app.tick();
    assert!(asked(&app).is_some());
}

#[test]
fn cancel_is_the_end_of_it() {
    let (t, mut app, fake) = setup();
    offer(&mut app, &denied(&t, &["a"]));
    press(&mut app, KeyCode::Char('n'));
    app.tick();
    assert!(app.dialog.is_none() && app.pending_monitor.is_none());
    assert!(fake.log.lock().unwrap().is_empty());
}

#[test]
fn nothing_else_leads_to_the_question() {
    let (t, mut app, _f) = setup();
    let report = denied(&t, &["a"]);

    let mut plain = report.clone();
    plain.denied = None;
    plain.warnings = vec!["a: Permission denied (os error 13)".into()];
    offer(&mut app, &plain);
    assert!(app.dialog.is_none(), "never read from the text");

    let mut cancelled = report.clone();
    cancelled.outcome = OpOutcome::Cancelled;
    offer(&mut app, &cancelled);
    assert!(app.dialog.is_none());

    // a server's panel
    assert_eq!(app.offer_sudo_delete(&report, false), None);
    app.tick();
    assert!(app.dialog.is_none());

    for (windows, root) in [(true, false), (false, true)] {
        app.sudo_gate = crate::app::sudo_delete_glue::SudoGate {
            windows,
            root,
            shared: |_| false,
        };
        assert_eq!(offer(&mut app, &report), None);
        assert!(app.dialog.is_none(), "{windows} {root}");
    }
}

#[cfg(unix)]
#[test]
fn more_than_one_command_line_holds_is_not_offered() {
    let (t, mut app, _f) = setup();
    let names: Vec<String> = (0..2000).map(|i| format!("a long name {i:040}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let note = offer(&mut app, &denied(&t, &names)).unwrap();
    assert!(note.contains("너무 많아"), "{note}");
    assert!(app.dialog.is_none());
}

#[test]
fn without_sudo_or_the_program_there_is_only_a_note() {
    let (t, mut app, _f) = setup();
    let mut report = denied(&t, &["a"]);
    report.denied.as_mut().unwrap().sudo = false;
    assert_eq!(offer(&mut app, &report).as_deref(), Some(" (sudo 없음)"));
    assert!(app.dialog.is_none());

    let mut report = denied(&t, &["a"]);
    report.denied.as_mut().unwrap().exe = None;
    let note = offer(&mut app, &report).unwrap();
    assert!(note.contains("다시 시작"), "{note}");
    assert!(app.dialog.is_none());
}

#[test]
fn the_question_waits_for_the_other_windows() {
    let (t, mut app, _f) = setup();
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_some());
    offer(&mut app, &denied(&t, &["a"]));
    assert!(asked(&app).is_none());
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(asked(&app).is_some());
}

#[test]
fn no_question_once_hdir_is_ending() {
    let (t, mut app, _f) = setup();
    app.offer_sudo_delete(&denied(&t, &["a"]), true);
    app.running = false;
    app.tick();
    assert!(app.dialog.is_none());
}

/// The whole way, with a folder that really does not let go of its file.
#[cfg(unix)]
#[test]
fn a_file_in_a_locked_folder_ends_in_the_question() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 || !crate::sudo_delete::tools().0 {
        eprintln!("skipped: root, or no sudo");
        return;
    }
    let (t, mut app, fake) = setup();
    let root = t.path().canonicalize().unwrap();
    let locked = root.join("bdir");
    let file = locked.join("한글 it's.txt");
    fs::write(&file, "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    let home = tempfile::tempdir().unwrap();
    app.home_dir = Some(home.path().to_path_buf());
    app.panels[0] = crate::panel::Panel::new(locked.clone());
    cursor_to(&mut app, "한글 it's.txt");
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    let start = Instant::now();
    let wait = |app: &mut App, done: &dyn Fn(&App) -> bool| {
        while !done(app) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{:?}",
                app.status
            );
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait(&mut app, &|a| a.perm_ready());
    yes(&mut app);
    wait(&mut app, &|a| asked(a).is_some());
    assert!(app.fail_box.is_empty(), "one window is enough");
    let (_, message, _, _) = asked(&app).unwrap();
    assert!(message.contains(&file.display().to_string()), "{message:?}");
    let Some((_, PendingAction::SudoDelete { targets, .. })) = &app.dialog else {
        unreachable!()
    };
    let record = crate::permdel::record_of(&file, &crate::permdel::Probe::real()).unwrap();
    assert_eq!(targets[0].record, Some(record));
    yes(&mut app);
    app.run_monitor(|go| Ok(go()));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    let log = fake.log.lock().unwrap();
    assert_eq!(log[0].0[..2], ["sudo", "--"].map(OsString::from));
    assert_eq!(log[0].0[3], "--delete-confirmed");
    assert_eq!(log[0].0.len(), 6, "the language and one item");
    assert!(file.exists(), "nothing but the fake ran");
}
