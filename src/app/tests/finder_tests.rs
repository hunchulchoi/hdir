//! HDIR-399: a move to the trash that the Finder does not answer can be
//! cancelled. The Finder here is a stand-in that moves into a temp folder.

use super::job_window::{advance, fake_mono};
use super::*;
use crate::i18n::{Lang, with_lang};
use crate::recycle::Load;
use crate::trash::{
    FakeTrash, RestoreResult, TrashBackend, TrashEntry, TrashError, Watch, delete_with,
    finder_cancelled_msg,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const SLOW: u64 = 4000;

/// A trash whose calls wait, as for the Finder, until answered or cancelled.
struct Slow {
    inner: FakeTrash,
    answer: AtomicBool,
    /// Answers one call with an error, and the next call waits again.
    fail_next: AtomicBool,
    calls: AtomicUsize,
    /// Moved by the time a call is stopped: the Finder went on with these.
    goes_on: Mutex<Vec<PathBuf>>,
}

impl Slow {
    fn new() -> Arc<Slow> {
        Arc::new(Slow {
            inner: FakeTrash::mac(),
            answer: AtomicBool::new(false),
            fail_next: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            goes_on: Mutex::default(),
        })
    }

    fn ask(&self, paths: &[PathBuf], watch: &Watch) -> Result<(), TrashError> {
        watch.asking(|| {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let start = Instant::now();
            while !watch.is_cut() && !self.answer.load(Ordering::SeqCst) {
                assert!(start.elapsed().as_secs() < 60, "never answered");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        if watch.is_cut() {
            self.inner.delete(&self.goes_on.lock().unwrap());
            return Err(TrashError {
                why: finder_cancelled_msg().into(),
                last: true,
            });
        }
        if self.fail_next.swap(false, Ordering::SeqCst) {
            self.answer.store(false, Ordering::SeqCst);
            return Err("not both".to_string().into());
        }
        self.inner.delete(paths);
        Ok(())
    }
}

impl TrashBackend for Slow {
    fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
        self.delete_watched(paths, &mut Load::default(), &Watch::default())
    }
    fn delete_watched(
        &self,
        paths: &[PathBuf],
        _: &mut Load,
        watch: &Watch,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        delete_with(
            paths,
            watch,
            |all| self.ask(all, watch),
            |p| self.ask(&[p.to_path_buf()], watch),
        )
    }
    fn list(&self) -> Result<Vec<TrashEntry>, String> {
        self.inner.list()
    }
    fn restore(&self, items: &[TrashEntry]) -> RestoreResult {
        self.inner.restore(items)
    }
    fn purge(&self, items: &[TrashEntry]) -> Result<(), String> {
        self.inner.purge(items)
    }
    fn open_os_trash(&self) -> Result<(), String> {
        self.inner.open_os_trash()
    }
    fn supports_view(&self) -> bool {
        false
    }
}

impl Drop for Slow {
    fn drop(&mut self) {
        self.answer.store(true, Ordering::SeqCst);
    }
}

fn wait_for(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    super::job_window::tick_until(app, what, ok);
}

/// A move to a server that is at its last step: the source of `a.txt`.
fn moving(trash: &Arc<Slow>) -> (TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    fs::write(&file, "A").unwrap();
    let dir = tmp.path().to_path_buf();
    let mut app = App::with_trash(dir.clone(), dir.clone(), trash.clone());
    app.mono = fake_mono;
    app.ask_guard = Duration::ZERO;
    app.job_window_after = Some(Duration::from_millis(500));
    let meta = tasks::Meta {
        kind: tasks::Kind::Move,
        ..Default::default()
    };
    let spec = Queued {
        what: What::Batches(Vec::new()),
        kind: JobKind::Move,
        src_panel: 0,
        src_at: (None, dir.clone()),
    };
    let id = app.queue.enqueue(meta, spec).id;
    app.queue.next_start();
    let its = Arc::clone(trash);
    let handle = JobHandle::spawn_scripted(move |ctl| {
        let went = its.delete_watched(&[file], &mut Load::default(), ctl.finder());
        let mut report = OpReport::failed("");
        report.outcome = OpOutcome::Done;
        match &went[0].1 {
            Ok(()) => report.copied = 1,
            Err(why) => {
                report.partial = 1;
                report.warnings.push(why.clone());
            }
        }
        report
    });
    app.job = Some(RunningJob {
        finder: finder_glue::FinderWait::new(handle.finder()),
        handle,
        view: ProgressView::new(JobKind::Move),
        kind: JobKind::Move,
        id,
        cancelling: false,
        src_panel: 0,
        src_cwd: dir,
        src_server: None,
    });
    asked(&mut app, trash);
    (tmp, app)
}

/// The Finder was asked, and the app has seen it.
fn asked(app: &mut App, trash: &Slow) {
    let start = Instant::now();
    while trash.calls.load(Ordering::SeqCst) == 0 {
        assert!(start.elapsed().as_secs() < 30, "never asked");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

/// Both files of the left folder are on their way to a Finder that is silent.
fn silent() -> (TempDir, App, Arc<Slow>) {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("a.txt"), "A").unwrap();
    fs::write(src.join("b.txt"), "B").unwrap();
    let trash = Slow::new();
    let mut app = App::with_trash(src, dst, trash.clone());
    app.mono = fake_mono;
    app.ask_guard = Duration::ZERO;
    app.job_window_after = Some(Duration::from_millis(500));
    for _ in 0..3 {
        press(&mut app, KeyCode::Char(' '));
    }
    assert_eq!(app.panels[0].selected.len(), 2);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    asked(&mut app, &trash);
    (tmp, app, trash)
}

fn later(app: &mut App, ms: u64) {
    advance(ms);
    app.tick();
}

fn done(app: &mut App) {
    wait_for(app, "the job ends", |a| a.task.is_none());
}

fn screen(app: &mut App) -> String {
    draw_text(app, 100, 30)
}

/// The words alone: the window breaks a long line where it must.
fn flat(screen: &str) -> String {
    screen
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '│')
        .collect()
}

fn left(tmp: &TempDir) -> [bool; 2] {
    ["src/a.txt", "src/b.txt"].map(|n| tmp.path().join(n).exists())
}

#[test]
fn the_window_says_that_the_finder_is_waited_for_after_four_seconds() {
    for (lang, says, offers) in [
        (
            Lang::Ko,
            "Finder의 답을 기다리는 중 · Finder가 띄운 창(암호·오류)이 가려져 있을 수 있음",
            "x·Del 취소",
        ),
        (
            Lang::En,
            "Waiting for the Finder · a box of its own (password, error) may be hidden behind this window",
            "x/Del cancel",
        ),
    ] {
        with_lang(lang, || {
            let (_t, mut app, trash) = silent();
            later(&mut app, SLOW - 1);
            let before = screen(&mut app);
            assert!(app.job_window().is_some());
            assert!(
                !flat(&before).contains("Finder") && !before.contains(offers),
                "{before}"
            );
            press(&mut app, KeyCode::Char('x'));
            later(&mut app, 1);
            let after = screen(&mut app);
            assert!(
                flat(&after).contains(&flat(says)) && after.contains(offers),
                "{after}"
            );
            trash.answer.store(true, Ordering::SeqCst);
            done(&mut app);
        });
    }
}

#[test]
fn a_cancel_stops_the_wait_and_what_is_still_there_stays_selected() {
    let (tmp, mut app, trash) = silent();
    later(&mut app, SLOW);
    press(&mut app, KeyCode::Char('x'));
    done(&mut app);
    assert_eq!(
        trash.calls.load(Ordering::SeqCst),
        1,
        "nothing more started"
    );
    assert_eq!(left(&tmp), [true, true]);
    assert_eq!(app.panels[0].selected.len(), 2);
    assert_eq!(app.queue.rows()[0].state, tasks::State::Cancelled);
    assert!(app.fail_box.is_empty() && app.dialog.is_none());
    let status = app.status.clone().unwrap();
    assert!(status.contains("취소함 2개"), "{status}");
    // its box stays when the program that asked is gone
    assert!(status.contains(crate::trash::finder_box_msg()), "{status}");
}

#[test]
fn what_the_finder_moved_anyway_counts_as_moved() {
    let (tmp, mut app, trash) = silent();
    let gone = app.panels[0].cwd.join("a.txt");
    trash.goes_on.lock().unwrap().push(gone);
    later(&mut app, SLOW);
    press(&mut app, KeyCode::Delete);
    done(&mut app);
    assert_eq!(left(&tmp), [false, true]);
    assert_eq!(app.panels[0].selected.len(), 1);
    let status = app.status.clone().unwrap();
    assert!(
        status.contains("휴지통: 1개") && status.contains("취소함 1개"),
        "{status}"
    );
    assert!(!app.undo.is_empty());
}

#[test]
fn a_cancel_that_came_too_late_does_not_speak_of_a_box() {
    let (tmp, mut app, trash) = silent();
    let dir = app.panels[0].cwd.clone();
    let both = ["a.txt", "b.txt"].map(|n| dir.join(n));
    trash.goes_on.lock().unwrap().extend(both);
    later(&mut app, SLOW);
    press(&mut app, KeyCode::Delete);
    done(&mut app);
    assert_eq!(left(&tmp), [false, false]);
    assert_eq!(app.status.as_deref(), Some("휴지통: 2개"));
}

#[test]
fn an_answer_before_four_seconds_changes_nothing() {
    let (tmp, mut app, trash) = silent();
    later(&mut app, SLOW - 1);
    trash.answer.store(true, Ordering::SeqCst);
    done(&mut app);
    assert_eq!(left(&tmp), [false, false]);
    assert_eq!(app.queue.rows()[0].state, tasks::State::Done);
}

#[test]
fn the_job_list_cancels_once_the_finder_is_slow() {
    let (tmp, mut app, _trash) = silent();
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::JobList);
    press(&mut app, KeyCode::Char('x'));
    let status = app.status.clone().unwrap();
    assert!(status.contains("취소할 수 없음"), "{status}");
    later(&mut app, SLOW);
    press(&mut app, KeyCode::Char('x'));
    done(&mut app);
    assert_eq!(left(&tmp), [true, true]);
    assert_eq!(app.queue.rows()[0].state, tasks::State::Cancelled);
}

#[test]
fn cancel_all_and_quit_stops_a_finder_that_is_slow() {
    // asked before the four seconds and after them
    for first in [0, SLOW] {
        let (tmp, mut app, _trash) = silent();
        later(&mut app, first);
        app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
        if first == 0 {
            assert!(app.running && app.task.is_some());
            later(&mut app, SLOW);
        }
        wait_for(&mut app, "quit", |a| !a.running);
        assert_eq!(left(&tmp), [true, true]);
    }
}

#[test]
fn a_cleanup_that_waits_for_the_finder_says_so_and_stops() {
    let tmp = tempfile::tempdir().unwrap();
    let name = "old setup.dmg";
    let file = tmp.path().join(name);
    fs::write(&file, "installer").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(400 * 86_400);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let trash = Slow::new();
    let dir = tmp.path().to_path_buf();
    let mut app = App::with_trash(dir.clone(), dir, trash.clone());
    app.mono = fake_mono;
    app.ask_guard = Duration::ZERO;
    app.job_window_after = Some(Duration::from_millis(500));
    app.panel_action(Action::CleanFolder);
    wait_for(&mut app, "scan", |a| {
        a.cleanup.as_ref().is_some_and(|v| !v.scanning())
    });
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "asked", |_| {
        trash.calls.load(Ordering::SeqCst) > 0
    });
    // the app sees the call before the clock moves
    app.tick();
    press(&mut app, KeyCode::Esc);
    later(&mut app, SLOW);
    let text = screen(&mut app);
    assert!(flat(&text).contains("Finder의답을기다리는중"), "{text}");
    press(&mut app, KeyCode::Char('x'));
    wait_for(&mut app, "done", |a| {
        !a.cleanup_deleting() && a.task.is_none()
    });
    assert!(file.exists());
    assert_eq!(app.queue.rows()[0].state, tasks::State::Cancelled);
    assert!(app.fail_box.is_empty());
    let status = app.status.clone().unwrap();
    assert!(status.contains(crate::trash::finder_box_msg()), "{status}");
}

#[test]
fn the_quit_window_agrees_with_the_job_window() {
    let (tmp, mut app, _trash) = silent();
    press(&mut app, KeyCode::Esc);
    app.refuse_quit(Leaving::Cd, Context::Panel);
    let fixed = "취소할 수 없음";
    let shot = screen(&mut app);
    assert!(shot.contains(fixed), "{shot}");
    later(&mut app, SLOW);
    let shot = screen(&mut app);
    assert!(shot.contains("#1 삭제") && !shot.contains(fixed), "{shot}");
    app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    let shot = screen(&mut app);
    assert!(shot.contains("· 취소 중…"), "{shot}");
    wait_for(&mut app, "quit", |a| !a.running);
    assert_eq!(left(&tmp), [true, true]);
}

/// HDIR-410: the source of a move to a server goes to the trash too.
#[test]
fn a_move_to_a_server_says_that_the_finder_is_waited_for_and_a_cancel_ends_it() {
    let trash = Slow::new();
    let (tmp, mut app) = moving(&trash);
    later(&mut app, SLOW - 1);
    let before = screen(&mut app);
    assert!(!flat(&before).contains("Finder의답"), "{before}");
    later(&mut app, 1);
    let after = screen(&mut app);
    assert!(flat(&after).contains("Finder의답을기다리는중"), "{after}");
    press(&mut app, KeyCode::Char('x'));
    wait_for(&mut app, "the job ends", |a| a.job.is_none());
    assert_eq!(trash.calls.load(Ordering::SeqCst), 1);
    assert!(tmp.path().join("a.txt").exists());
}

/// A Finder that answers soon is let finish: what it does once it is cut off
/// is not known.
#[test]
fn a_cancel_of_a_move_waits_for_a_finder_that_is_not_slow_yet() {
    let trash = Slow::new();
    let (tmp, mut app) = moving(&trash);
    later(&mut app, 600);
    press(&mut app, KeyCode::Char('x'));
    assert!(app.job.as_ref().unwrap().cancelling);
    later(&mut app, SLOW - 601);
    assert!(!app.job.as_ref().unwrap().handle.finder().is_cut());
    trash.answer.store(true, Ordering::SeqCst);
    wait_for(&mut app, "the job ends", |a| a.job.is_none());
    assert!(!tmp.path().join("a.txt").exists());
    // the same cancel gets to one that is slow by then
    let trash = Slow::new();
    let (tmp, mut app) = moving(&trash);
    later(&mut app, 600);
    press(&mut app, KeyCode::Char('x'));
    later(&mut app, SLOW);
    wait_for(&mut app, "the job ends", |a| a.job.is_none());
    assert!(tmp.path().join("a.txt").exists());
}

#[test]
fn hdir_ends_in_time_although_the_finder_does_not_answer() {
    let trash = Slow::new();
    let (tmp, mut app) = moving(&trash);
    let mut said = Vec::new();
    app.quit_job(Duration::from_secs(4), &mut said);
    let said = String::from_utf8(said).unwrap();
    assert!(!said.contains("아직 끝나지 않음"), "{said}");
    assert!(tmp.path().join("a.txt").exists());
}

/// HDIR-417: the one that is out may answer, and the next is not started.
#[test]
fn a_cancel_of_a_delete_lets_a_quick_call_answer_although_one_was_slow() {
    let (tmp, mut app, trash) = silent();
    later(&mut app, SLOW);
    // the call for both answers late, and with an error: one by one now
    trash.fail_next.store(true, Ordering::SeqCst);
    trash.answer.store(true, Ordering::SeqCst);
    wait_for(&mut app, "the next call", |_| {
        trash.calls.load(Ordering::SeqCst) == 2
    });
    app.tick();
    press(&mut app, KeyCode::Char('x'));
    later(&mut app, SLOW - 1);
    assert!(app.task.is_some(), "it was cut off");
    trash.answer.store(true, Ordering::SeqCst);
    done(&mut app);
    assert_eq!(trash.calls.load(Ordering::SeqCst), 2, "started after it");
    assert_eq!(left(&tmp), [false, true]);
    // it answered: no box of its own is left to close
    assert_eq!(app.status.as_deref(), Some("휴지통: 1개, 취소함 1개"));
}

/// Without this the Finder would go on after hdir is gone, with what hdir
/// said was not moved. No tick runs any more by then.
#[test]
fn a_delete_the_finder_does_not_answer_is_cut_off_when_hdir_is_ended() {
    let (tmp, mut app, trash) = silent();
    app.terminate();
    let mut said = Vec::new();
    let start = Instant::now();
    assert!(!app.quit_jobs(Duration::from_secs(4), &mut said));
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "waited to the end"
    );
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("취소함 2개"), "{said}");
    assert!(!said.contains("진행 중"), "{said}");
    assert_eq!(trash.calls.load(Ordering::SeqCst), 1);
    assert_eq!(left(&tmp), [true, true]);
}

/// One that answers in that time is done, and nothing more is started.
#[test]
fn a_finder_that_answers_while_hdir_ends_is_not_cut_off() {
    for fails in [false, true] {
        let (tmp, mut app, trash) = silent();
        trash.fail_next.store(fails, Ordering::SeqCst);
        app.terminate();
        trash.answer.store(true, Ordering::SeqCst);
        let mut said = Vec::new();
        let clean = app.quit_jobs(Duration::from_secs(30), &mut said);
        assert_eq!(clean, !fails);
        assert_eq!(trash.calls.load(Ordering::SeqCst), 1);
        assert_eq!(left(&tmp), [fails, fails]);
    }
}

/// What else hdir waits for at its end may have used up the time.
#[test]
fn the_finder_is_cut_off_also_when_no_time_is_left() {
    let (tmp, mut app, _trash) = silent();
    app.terminate();
    let mut said = Vec::new();
    app.quit_jobs(Duration::ZERO, &mut said);
    assert!(app.task.is_none(), "not taken in");
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("취소함 2개"), "{said}");
    assert_eq!(left(&tmp), [true, true]);
}
