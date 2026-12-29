//! HDIR-336: a job that takes a while opens a window of its own.

use super::*;
use crate::i18n::{Lang, with_lang};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

const GUARD: u64 = 400;
const AFTER: u64 = 500;

thread_local! {
    static NOW_MS: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn advance(ms: u64) {
    NOW_MS.with(|n| n.set(n.get() + ms));
}

pub(super) fn fake_mono() -> Instant {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    // (one base for all threads, so it may be older than the app of a later
    // test, whose own clock begins as it is made: hours ahead of that)
    let base = BASE.get_or_init(|| Instant::now() + Duration::from_secs(36_000));
    *base + Duration::from_millis(NOW_MS.with(Cell::get))
}

pub(super) fn tick_until(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(30);
    while !ok(app) {
        assert!(std::time::Instant::now() < end, "timed out: {what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits for the worker to get there, then ticks once: the app must have seen
/// the job before the fake clock moves, or the job is born after it.
pub(super) fn wait_reached(app: &mut App, reached: &AtomicBool) {
    let end = std::time::Instant::now() + Duration::from_secs(30);
    while !reached.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < end,
            "the worker never got there"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

/// Holds the worker inside its first chunk until opened (or dropped).
pub(super) struct Gate {
    open: Arc<AtomicBool>,
    pub(super) reached: Arc<AtomicBool>,
}

impl Gate {
    pub(super) fn hook(app: &mut App) -> Gate {
        let gate = Gate {
            open: Arc::default(),
            reached: Arc::default(),
        };
        let (open, reached) = (gate.open.clone(), gate.reached.clone());
        app.copy_hook = Some(Arc::new(move |_| {
            reached.store(true, Ordering::SeqCst);
            while !open.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
        gate
    }

    pub(super) fn release(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.release();
    }
}

fn timed() -> (TempDir, App) {
    let (tmp, mut app) = fixture_job();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    app.ask_idle = Some(Duration::from_secs(1));
    app.job_window_after = Some(Duration::from_millis(AFTER));
    (tmp, app)
}

fn copy(app: &mut App, name: &str) {
    let i = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap();
    app.panels[0].cursor = i;
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::F(5));
    press(app, KeyCode::Enter);
}

/// A copy of a.txt held in the middle.
fn held() -> (TempDir, App, Gate) {
    let (tmp, mut app) = timed();
    let gate = Gate::hook(&mut app);
    copy(&mut app, "a.txt");
    wait_reached(&mut app, &gate.reached);
    (tmp, app, gate)
}

fn open_window(app: &mut App) {
    advance(AFTER);
    app.tick();
    assert!(app.job_window().is_some(), "the window is open");
}

/// Past the guard of a window that just opened.
fn settled(app: &mut App) {
    open_window(app);
    advance(GUARD + 1);
}

/// (HDIR-493) The path line names no key that the window takes.
#[test]
fn under_the_window_no_key_of_the_panel_is_named() {
    let (_tmp, mut app, gate) = held();
    app.panels[0].set_filter("a");
    let named = app.clear_keys();
    assert!(named.0.is_none() && named.1.is_some(), "{named:?}");
    settled(&mut app);
    assert_eq!(app.clear_keys(), (None, None));
    end(&mut app, &gate);
}

fn cancelling(app: &App) -> bool {
    app.job.as_ref().is_some_and(|j| j.cancelling)
}

fn end(app: &mut App, gate: &Gate) {
    gate.release();
    app.dialog = None;
    wait_idle(app);
    app.tick();
}

fn leader_w(app: &mut App) {
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('w'));
}

#[test]
fn the_window_opens_after_half_a_second_and_not_before() {
    let (_t, mut app, gate) = held();
    advance(AFTER - 1);
    app.tick();
    assert_eq!(app.job_window(), None);
    advance(1);
    app.tick();
    assert_eq!(app.job_window(), Some(1));
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("a.txt") && text.contains("x·Del"), "{text}");
    end(&mut app, &gate);
}

#[test]
fn the_app_draws_it_on_a_very_small_screen() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    let text = draw_text(&mut app, 40, 15);
    println!("--- app 40x15\n{text}");
    for want in [
        // what (the route is what → where) and where to
        "a.txt",
        "dst ",
        "x·Del 취소",
        "Esc 숨기기",
        "G·End 따라가기",
        "w 작업 목록",
    ] {
        assert!(text.contains(want), "no {want:?}\n{text}");
    }
    end(&mut app, &gate);
}

#[test]
fn a_quick_job_never_opens_it() {
    let (_t, mut app) = timed();
    copy(&mut app, "a.txt");
    wait_idle(&mut app);
    advance(AFTER * 4);
    app.tick();
    assert_eq!(app.job_window(), None);
}

#[test]
fn esc_hides_the_window_and_the_job_goes_on() {
    let (tmp, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.job_window(), None);
    advance(AFTER * 4);
    app.tick();
    assert_eq!(app.job_window(), None, "the same job does not reopen it");
    assert!(!cancelling(&app));
    end(&mut app, &gate);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "A"
    );
}

/// The status row: the last but one.
fn status_row(app: &mut App) -> String {
    let text = draw_text(app, 80, 24);
    let rows: Vec<&str> = text.lines().collect();
    rows[rows.len() - 2].to_string()
}

#[test]
fn after_hiding_no_later_esc_cancels_the_job_and_the_status_says_how_to_look() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    for wait in [500, 2000, 60_000] {
        advance(wait);
        press(&mut app, KeyCode::Esc);
        assert!(!cancelling(&app), "after {wait} ms");
        let row = status_row(&mut app);
        assert!(row.contains("Esc") && row.contains("\\ w"), "{row}");
    }
    // a held key too
    for _ in 0..20 {
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        advance(30);
    }
    assert!(!cancelling(&app));
    end(&mut app, &gate);
}

#[test]
fn the_hint_outlasts_a_progress_line_and_then_goes() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    app.status = Some("복사 중 0/1".into());
    assert!(status_row(&mut app).contains("\\ w"));
    advance(5000);
    app.tick();
    assert!(status_row(&mut app).contains("복사 중 0/1"));
    end(&mut app, &gate);
}

#[test]
fn another_key_takes_the_hint_away_and_a_cancel_says_its_own() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(status_row(&mut app).contains("\\ w"));
    leader_w(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('x'));
    assert!(cancelling(&app));
    // the window covers the status row: what that row is given
    assert_eq!(app.esc_hint(), None, "the hint is gone");
    let status = app.status.clone().unwrap();
    assert!(status.contains("취소 중"), "{status}");
    end(&mut app, &gate);
}

#[test]
fn esc_stops_at_a_spared_archive_and_leaves_what_runs_beside_it() {
    let (tmp, mut app) = timed();
    app.start_pack(
        vec![tmp.path().join("src/a.txt")],
        tmp.path().join("out.zip"),
        crate::archive::Kind::Zip,
        false,
    );
    advance(AFTER);
    app.tick_job_window();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    app.start_checksum_single();
    let checksum = app.checksum.as_ref().expect("started").cancel.clone();
    press(&mut app, KeyCode::Esc);
    assert!(!checksum.load(Ordering::SeqCst));
    assert!(status_row(&mut app).contains("\\ w"));
}

#[test]
fn a_job_that_never_had_a_window_still_cancels_on_esc() {
    for config in ["", "job_window = false\n"] {
        let (_t, mut app, gate) = held();
        let cfg = config_with(config);
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        if !config.is_empty() {
            advance(AFTER * 4);
            app.tick();
        }
        assert_eq!(app.job_window(), None);
        press(&mut app, KeyCode::Esc);
        assert!(cancelling(&app), "{config:?}");
        end(&mut app, &gate);
    }
}

#[test]
fn a_window_opened_by_hand_also_keeps_esc_off_the_job() {
    let (_t, mut app, gate) = held();
    leader_w(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.job_window(), Some(1));
    press(&mut app, KeyCode::Esc);
    advance(GUARD * 3);
    press(&mut app, KeyCode::Esc);
    assert!(!cancelling(&app));
    end(&mut app, &gate);
}

#[test]
fn an_archive_with_a_window_is_not_cancelled_by_esc() {
    let (tmp, mut app) = timed();
    app.start_pack(
        vec![tmp.path().join("src/a.txt")],
        tmp.path().join("out.zip"),
        crate::archive::Kind::Zip,
        false,
    );
    advance(AFTER);
    app.tick_job_window();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    advance(GUARD * 3);
    press(&mut app, KeyCode::Esc);
    let pack = app.pack.as_ref().expect("its end is not looked at yet");
    assert!(!pack.cancel.load(Ordering::SeqCst));
}

#[test]
fn a_held_esc_over_the_end_of_a_hidden_job_does_not_cancel_the_next() {
    let (_t, mut app) = timed();
    let open = [
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    ];
    let [first, second] = open.clone();
    app.copy_hook = Some(Arc::new(move |p| {
        let gate = if p.ends_with("a.txt") {
            &first
        } else {
            &second
        };
        while !gate.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }));
    let gates = open.map(|open| Gate {
        open,
        reached: Arc::default(),
    });
    copy(&mut app, "a.txt");
    app.tick();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    copy(&mut app, "b.txt");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    gates[0].release();
    tick_until(&mut app, "job 2", |a| {
        a.job.as_ref().is_some_and(|j| j.id == 2)
    });
    advance(30);
    press(&mut app, KeyCode::Esc);
    assert!(!cancelling(&app), "the key was still down");
    gates[1].release();
    wait_idle(&mut app);
}

/// A copy of a.txt that has asked whether to overwrite, never windowed.
fn asking() -> (TempDir, App) {
    let (tmp, mut app) = timed();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    copy(&mut app, "a.txt");
    tick_until(&mut app, "asks", |a| {
        matches!(a.dialog, Some((_, PendingAction::Conflict)))
    });
    (tmp, app)
}

fn palette_cancel(app: &mut App) {
    press_mods(app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    assert!(app.palette.is_some());
    type_text(app, "cancel_job");
    press(app, KeyCode::Enter);
    assert!(app.palette.is_none());
}

#[test]
fn one_rule_keeps_the_panels_cancel_off_a_windowed_job_and_an_asking_one() {
    // an ordinary job: neither, so the palette's cancel takes it
    let (_t, mut app, gate) = held();
    assert!(!app.panel_esc_spares(1));
    palette_cancel(&mut app);
    assert!(cancelling(&app), "an ordinary job");
    end(&mut app, &gate);

    // its window has opened
    let (_t, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    advance(GUARD + 1);
    assert!(app.panel_esc_spares(1));
    palette_cancel(&mut app);
    assert!(!cancelling(&app), "windowed");
    end(&mut app, &gate);

    // it waits for an answer, put aside, and has had no window
    let (tmp, mut app) = asking();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    assert!(app.panel_esc_spares(1), "asking");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    palette_cancel(&mut app);
    assert!(!cancelling(&app), "asking");
    // the job list still cancels it
    leader_w(&mut app);
    press(&mut app, KeyCode::Delete);
    assert!(cancelling(&app));
    wait_idle(&mut app);
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn x_and_del_cancel_the_job() {
    for key in [KeyCode::Char('x'), KeyCode::Delete] {
        let (tmp, mut app, gate) = held();
        settled(&mut app);
        app.burst = true;
        press(&mut app, key);
        app.burst = false;
        assert!(!cancelling(&app), "one of a paste");
        advance(GUARD + 1);
        press(&mut app, key);
        assert!(cancelling(&app), "{key:?}");
        assert!(app.job_window().is_some(), "until the job is over");
        end(&mut app, &gate);
        assert_eq!(app.job_window(), None);
        assert!(!tmp.path().join("dst/a.txt").exists());
    }
}

#[test]
fn keys_typed_ahead_do_nothing_in_a_window_that_just_opened() {
    let (_t, mut app, gate) = held();
    open_window(&mut app);
    for key in [KeyCode::Char('x'), KeyCode::Delete, KeyCode::Esc] {
        advance(GUARD - 1);
        press(&mut app, key);
        assert!(!cancelling(&app), "{key:?}");
        assert!(app.job_window().is_some(), "{key:?}");
    }
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('x'));
    assert!(cancelling(&app));
    end(&mut app, &gate);
}

#[test]
fn it_waits_for_keys_to_stop() {
    let (_t, mut app, gate) = held();
    for _ in 0..4 {
        advance(GUARD - 100);
        press(&mut app, KeyCode::Down);
        app.tick();
        assert_eq!(app.job_window(), None, "keys are still coming");
    }
    advance(GUARD);
    app.tick();
    assert!(app.job_window().is_some());
    end(&mut app, &gate);
}

#[test]
fn never_over_an_input_a_menu_or_the_job_list() {
    let (_t, mut app, gate) = held();
    for (open, close) in [
        (vec![KeyCode::F(7)], KeyCode::Esc),
        (vec![KeyCode::Char('\\')], KeyCode::Esc),
        (vec![KeyCode::F(9)], KeyCode::Esc),
        (vec![KeyCode::Char('\\'), KeyCode::Char('w')], KeyCode::Esc),
    ] {
        for k in &open {
            press(&mut app, *k);
        }
        advance(AFTER * 4);
        app.tick();
        assert_eq!(app.job_window(), None, "{open:?}");
        press(&mut app, close);
    }
    advance(AFTER);
    app.tick();
    assert!(app.job_window().is_some());
    end(&mut app, &gate);
}

#[test]
fn leader_w_opens_a_hidden_window_again() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    advance(GUARD + 1);
    leader_w(&mut app);
    assert_eq!(app.job_window(), Some(1));
    assert!(app.job_list.is_none());
    // from the window, w is the list of jobs
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('w'));
    assert!(app.job_list.is_some() && app.job_window().is_none());
    // Enter on the running job's row opens the window too
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.job_window(), Some(1));
    end(&mut app, &gate);
}

#[test]
fn a_window_that_never_opened_leaves_leader_w_to_the_list() {
    let (_t, mut app, gate) = held();
    leader_w(&mut app);
    assert!(app.job_list.is_some());
    assert_eq!(app.job_window(), None);
    end(&mut app, &gate);
}

#[test]
fn scrolling_up_stops_following_and_end_or_g_resumes() {
    for resume in [KeyCode::End, KeyCode::Char('G')] {
        let (_t, mut app, gate) = held();
        settled(&mut app);
        let sink = app.job.as_ref().unwrap().handle.lines();
        for i in 0..100 {
            sink.push(
                crate::job_window::Mark::Done,
                Path::new(&format!("n{i:03}")),
            );
        }
        advance(200);
        app.tick();
        assert!(draw_text(&mut app, 80, 24).contains("n099"));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::PageUp);
        assert!(!draw_text(&mut app, 80, 24).contains("n099"));
        press(&mut app, resume);
        assert!(draw_text(&mut app, 80, 24).contains("n099"), "{resume:?}");
        end(&mut app, &gate);
    }
}

#[test]
fn it_closes_by_itself_when_all_went_well_and_the_status_keeps_the_result() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    end(&mut app, &gate);
    assert_eq!(app.job_window(), None);
    assert!(app.fail_box.is_empty());
    let status = app.status.clone().unwrap();
    assert_eq!(status, "복사 완료: 1개", "{status}");
    // an Esc meant for the window that just went does nothing; other keys do
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.status.as_deref(), Some(status.as_str()));
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_some());
}

#[cfg(unix)]
#[test]
fn a_failure_closes_it_and_the_failure_window_lists_it() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, mut app, gate) = held();
    settled(&mut app);
    let dst = tmp.path().join("dst");
    fs::set_permissions(&dst, fs::Permissions::from_mode(0o500)).unwrap();
    if fs::write(dst.join("probe"), "").is_ok() {
        return; // root: nothing is refused
    }
    end(&mut app, &gate);
    fs::set_permissions(&dst, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(app.job_window(), None);
    assert!(app.fail_box_visible(), "{:?}", app.status);
}

#[test]
fn a_failure_opens_a_hidden_window_once() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    press(&mut app, KeyCode::Esc);
    let sink = app.job.as_ref().unwrap().handle.lines();
    sink.push(crate::job_window::Mark::Failed, Path::new("bad 1"));
    advance(GUARD + 1);
    app.tick();
    assert!(
        app.job_window().is_some(),
        "a failure is worth another look"
    );
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    sink.push(crate::job_window::Mark::Failed, Path::new("bad 2"));
    advance(AFTER * 4);
    app.tick();
    assert_eq!(app.job_window(), None, "only once");
    end(&mut app, &gate);
}

#[test]
fn the_jobs_question_opens_over_the_window() {
    let (tmp, mut app) = timed();
    fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
    app.panels[1].reload();
    let gate = Gate::hook(&mut app);
    for name in ["a.txt", "b.txt"] {
        let i = app.panels[0]
            .entries
            .iter()
            .position(|e| e.name == name)
            .unwrap();
        app.panels[0].cursor = i;
        press(&mut app, KeyCode::Char(' '));
    }
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_reached(&mut app, &gate.reached);
    settled(&mut app);
    gate.release();
    tick_until(&mut app, "asks", |a| {
        matches!(a.dialog, Some((_, PendingAction::Conflict)))
    });
    assert!(app.job_window().is_some(), "still open underneath");
    // typed ahead of the question: it does not cancel the job
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_some() && !cancelling(&app));
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
    app.tick();
    assert_eq!(app.job_window(), None);
}

/// A copy of a.txt and b.txt with its window up, long past the window's own
/// guard, and then b.txt's question over it.
fn asking_over_the_window() -> (TempDir, App, Gate) {
    let (tmp, mut app) = timed();
    fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
    app.panels[1].reload();
    let gate = Gate::hook(&mut app);
    for name in ["a.txt", "b.txt"] {
        let i = app.panels[0]
            .entries
            .iter()
            .position(|e| e.name == name)
            .unwrap();
        app.panels[0].cursor = i;
        press(&mut app, KeyCode::Char(' '));
    }
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_reached(&mut app, &gate.reached);
    settled(&mut app);
    gate.release();
    tick_until(&mut app, "asks", |a| {
        matches!(a.dialog, Some((_, PendingAction::Conflict)))
    });
    assert!(app.job_window().is_some(), "still open underneath");
    (tmp, app, gate)
}

#[test]
fn del_and_x_on_a_question_never_reach_the_window_under_it() {
    for key in [KeyCode::Delete, KeyCode::Char('x')] {
        // at once, and once the question has been read
        for wait in [0, GUARD + 1] {
            let (tmp, mut app, _gate) = asking_over_the_window();
            advance(wait);
            press(&mut app, key);
            assert!(!cancelling(&app), "{key:?} after {wait} ms");
            assert!(app.job_window().is_some(), "{key:?} after {wait} ms");
            // the question is still to be answered
            assert!(app.dialog.is_some() || app.pending_conflict.is_some());
            app.job.as_ref().unwrap().handle.cancel();
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "OLD"
            );
        }
    }
}

#[test]
fn a_held_del_that_put_the_question_away_does_not_go_on_to_cancel() {
    let (_t, mut app, _gate) = asking_over_the_window();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Delete);
    assert!(app.dialog.is_none());
    // the key stays down: the first repeat is late, the others quick
    for wait in [600, 100, 100] {
        advance(wait);
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Delete,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        assert!(!cancelling(&app), "after {wait} ms");
    }
    // let go and pressed again, it is for the window
    advance(2000);
    press(&mut app, KeyCode::Delete);
    assert!(cancelling(&app));
    wait_idle(&mut app);
}

#[test]
fn a_log_follow_with_the_keys_is_not_covered_and_the_status_says_how_to_look() {
    let (_t, mut app, gate) = held();
    let i = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "b.txt")
        .unwrap();
    app.panels[0].cursor = i;
    app.panel_action(Action::FollowLog);
    let focused = |a: &App| a.follow_takes_keys();
    if !focused(&app) {
        press(&mut app, KeyCode::Tab);
    }
    assert!(focused(&app), "no focus");
    advance(AFTER * 4);
    assert!(app.tick(), "the hint is drawn");
    assert_eq!(app.job_window(), None);
    let text = draw_text(&mut app, 120, 30);
    assert!(
        text.contains("작업 #1 진행 중: ") && text.contains("\\ w"),
        "{text}"
    );
    // back on the panel it opens, and the hint goes
    press(&mut app, KeyCode::Tab);
    assert!(!focused(&app));
    advance(GUARD);
    app.tick();
    assert!(app.job_window().is_some());
    assert!(!draw_text(&mut app, 120, 30).contains("진행 중: "));
    end(&mut app, &gate);
}

#[test]
fn the_config_turns_auto_open_off() {
    let (_t, mut app, gate) = held();
    let cfg = config_with("job_window = false\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    advance(AFTER * 4);
    app.tick();
    assert_eq!(app.job_window(), None);
    // by hand it still opens
    leader_w(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.job_window(), Some(1));
    end(&mut app, &gate);
}

#[test]
fn an_archive_being_made_opens_it_with_what_is_unknown_blank() {
    with_lang(Lang::En, || {
        let (tmp, mut app) = timed();
        let dest = tmp.path().join("out.zip");
        app.start_pack(
            vec![tmp.path().join("src/a.txt")],
            dest,
            crate::archive::Kind::Zip,
            false,
        );
        // its end is not looked at until the next tick
        advance(AFTER);
        app.tick_job_window();
        assert!(app.job_window().is_some());
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("out.zip"), "{text}");
        assert!(!text.contains('%') && !text.contains("B/s"), "{text}");
        tick_until(&mut app, "packed", |a| a.pack.is_none());
        app.tick();
        assert_eq!(app.job_window(), None);
    });
}

#[test]
fn a_permanent_delete_opens_it_and_lists_what_went() {
    with_lang(Lang::En, || {
        let (tmp, mut app) = timed();
        let open = Arc::new(AtomicBool::new(false));
        let gate = open.clone();
        // the line of a.txt is in once the worker is at b.txt
        let at_b = Arc::new(AtomicBool::new(false));
        let reached = at_b.clone();
        app.perm_delete_hook = Some(Arc::new(move |p| {
            if p.ends_with("b.txt") {
                reached.store(true, Ordering::SeqCst);
            }
            while p.ends_with("b.txt") && !gate.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
        // spelled as the panel does: the temp folder may be behind a link
        let root = crate::platform::canonicalize(&tmp.path().join("src")).unwrap();
        let targets = ["a.txt", "b.txt"]
            .map(|n| crate::permdel::Target {
                path: root.join(n),
                kind: crate::permdel::Kind::File,
                record: crate::permdel::record_of(&root.join(n), &crate::permdel::Probe::real())
                    .map_err(|e| Some(e.to_string())),
                listing_stale: false,
            })
            .to_vec();
        app.run_permanent_delete(targets, &[]);
        assert!(app.job.is_some(), "it started at once, through the line");
        app.tick();
        advance(AFTER);
        tick_until(&mut app, "at b.txt", |_| at_b.load(Ordering::SeqCst));
        advance(200);
        app.tick();
        assert!(app.job_window().is_some());
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("deleted") && text.contains("a.txt"), "{text}");
        open.store(true, Ordering::SeqCst);
        wait_idle(&mut app);
        app.tick();
        assert_eq!(app.job_window(), None);
    });
}

#[test]
fn the_program_opens_it_after_half_a_second() {
    let tmp = tempfile::tempdir().unwrap();
    let args = vec![tmp.path().as_os_str().to_owned()];
    let crate::startup::Prepared::Run(launch) = crate::startup::prepare(args, false) else {
        panic!("expected Run");
    };
    assert_eq!(
        launch.app.job_window_after,
        Some(Duration::from_millis(500))
    );
}

// --- the status texts that name the job list's key (coordinator's addition)

#[test]
fn a_queued_job_names_the_leader_path_to_the_list() {
    let (_t, mut app, gate) = held();
    copy(&mut app, "b.txt");
    let status = app.status.clone().unwrap();
    assert!(
        status.contains("\\ w") && !status.contains("Alt+J"),
        "{status}"
    );
    end(&mut app, &gate);
}

#[test]
fn the_menu_item_follows_the_users_keys() {
    for (cfg, want) in [
        ("", "\\ w"),
        ("[keys]\nleader_key = \";\"\n", "; w"),
        ("[keys]\nleader_key = \"none\"\n", "Alt+J"),
        (
            "[keys]\nleader_key = \"none\"\n[keys.bind]\njob_list = [\"Ctrl+B\"]\n",
            "Ctrl+B",
        ),
    ] {
        let (_t, mut app) = fixture_job();
        let cfg_dir = config_with(cfg);
        app.configure(Some(cfg_dir.path().to_path_buf()), Some("truecolor"));
        press(&mut app, KeyCode::F(9));
        let item = app.menu.as_ref().unwrap().menu.items[MENU_JOBS].clone();
        assert!(item.ends_with(&format!("({want})")), "{cfg:?}: {item}");
    }
}

#[test]
fn a_full_line_and_a_refused_delete_name_the_same_key() {
    let (_t, mut app) = fixture_job();
    let cfg = config_with("[keys]\nleader_key = \";\"\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    for text in [app.line_full(), app.perm_busy_msg()] {
        assert!(text.contains("; w") && !text.contains("Alt+J"), "{text}");
    }
}

#[test]
fn a_question_put_aside_is_named_in_the_window() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    app.pending_conflict = Some(PathBuf::from("x"));
    app.ask_put_aside = true;
    let text = draw_text(&mut app, 80, 24);
    assert!(
        text.lines()
            .any(|l| l.contains("│ 작업 #1이 덮어쓸지 묻고 있음: Esc 후 \\ w")),
        "{text}"
    );
    app.pending_conflict = None;
    end(&mut app, &gate);
}

#[test]
fn a_copy_started_by_a_key_shows_its_speed() {
    let (tmp, mut app) = timed();
    fs::write(tmp.path().join("src/big.bin"), vec![7u8; 8 << 20]).unwrap();
    app.panels[0].reload();
    let open = Arc::new(AtomicBool::new(false));
    let reached = Arc::new(AtomicBool::new(false));
    let chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (o, r) = (open.clone(), reached.clone());
    app.copy_hook = Some(Arc::new(move |_| {
        if chunks.fetch_add(1, Ordering::SeqCst) == 1 {
            r.store(true, Ordering::SeqCst);
            while !o.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    let gate = Gate {
        open,
        reached: reached.clone(),
    };
    copy(&mut app, "big.bin");
    wait_reached(&mut app, &reached);
    advance(2000);
    app.tick();
    assert!(app.job_window().is_some());
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("B/s"), "{text}");
    end(&mut app, &gate);
}

#[test]
fn a_failed_line_pushed_out_of_the_window_is_still_in_the_failure_window() {
    let (tmp, mut app) = timed();
    let open = Arc::new(AtomicBool::new(false));
    let reached = Arc::new(AtomicBool::new(false));
    let (o, r) = (open.clone(), reached.clone());
    app.perm_delete_hook = Some(Arc::new(move |p| {
        if p.ends_with("b.txt") {
            r.store(true, Ordering::SeqCst);
            while !o.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }));
    let gate = Gate {
        open,
        reached: reached.clone(),
    };
    let root = crate::platform::canonicalize(&tmp.path().join("src")).unwrap();
    let targets = ["gone '한 글'.txt", "b.txt"]
        .map(|n| crate::permdel::Target {
            path: root.join(n),
            kind: crate::permdel::Kind::File,
            record: crate::permdel::record_of(&root.join(n), &crate::permdel::Probe::real())
                .map_err(|e| Some(e.to_string())),
            listing_stale: false,
        })
        .to_vec();
    app.run_permanent_delete(targets, &[]);
    wait_reached(&mut app, &reached);
    let sink = app.job.as_ref().unwrap().handle.lines();
    for i in 0..1500 {
        sink.push(
            crate::job_window::Mark::Done,
            Path::new(&format!("n{i:04}")),
        );
    }
    open_window(&mut app);
    advance(200);
    app.tick();
    let text = draw_text(&mut app, 80, 24);
    // no failed line is left on screen (a line's word has two spaces after it)
    assert!(text.contains("n1499") && !text.contains("실패  "), "{text}");
    assert!(text.contains("실패 1"), "the count keeps it: {text}");
    end(&mut app, &gate);
    let listed: Vec<String> = app
        .fail_box
        .waiting()
        .flat_map(|f| f.details.clone())
        .collect();
    assert!(
        listed.iter().any(|d| d.starts_with("gone '한 글'.txt")),
        "{listed:?}"
    );
}

#[test]
fn a_program_giving_the_terminal_back_is_one_return() {
    let (_t, mut app) = fixture_job();
    app.terminal_returned();
    assert_eq!(app.returns, 1);
}

// --- review of PR #289

use super::cleanup_view_app::{gated_as, settle_delete, start_delete_of_two, wait_entered};

/// A cleanup's trash move held in the trash, with its view closed.
fn cleaning() -> (TempDir, App, Fake, std::sync::mpsc::Sender<()>) {
    let (d, mut app, fake, entered, release) = gated_as(false, None);
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    app.job_window_after = Some(Duration::from_millis(AFTER));
    start_delete_of_two(&mut app);
    wait_entered(&mut app, &entered);
    press(&mut app, KeyCode::Char('q'));
    app.tick();
    settled(&mut app);
    (d, app, fake, release)
}

#[test]
fn a_cleanup_with_a_window_is_not_cancelled_by_the_panels_esc_or_palette() {
    let (_d, mut app, fake, release) = cleaning();
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.job_window(), None);
    advance(GUARD * 3);
    press(&mut app, KeyCode::Esc);
    // the `cancel_job` key (the palette offers it for copy and move only)
    app.panel_action(Action::CancelJob);
    release.send(()).unwrap();
    release.send(()).unwrap();
    settle_delete(&mut app);
    assert_eq!(fake.count(), 2, "both went");
}

#[test]
fn x_and_del_in_the_window_cancel_a_cleanup() {
    for key in [KeyCode::Char('x'), KeyCode::Delete] {
        let (_d, mut app, fake, release) = cleaning();
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("x·Del 취소"), "{text}");
        press(&mut app, key);
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("취소 중"), "{key:?}\n{text}");
        release.send(()).unwrap();
        release.send(()).unwrap();
        settle_delete(&mut app);
        assert_eq!(fake.count(), 1, "{key:?}");
    }
}

#[test]
fn a_trash_move_says_in_its_window_that_it_cannot_be_cancelled() {
    let (_d, mut app, _fake, entered, release) = gated_as(false, None);
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    app.job_window_after = Some(Duration::from_millis(AFTER));
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::F(8));
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    wait_entered(&mut app, &entered);
    app.tick();
    settled(&mut app);
    let before = draw_text(&mut app, 80, 24);
    assert!(!before.contains("취소할 수 없음"), "{before}");
    let status = app.status.clone();
    for key in [KeyCode::Char('x'), KeyCode::Delete] {
        press(&mut app, key);
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("취소할 수 없음"), "{key:?}\n{text}");
        assert_eq!(app.status, status, "{key:?}");
    }
    release.send(()).unwrap();
    wait_idle(&mut app);
}

#[test]
fn del_held_across_the_close_of_the_window_opens_no_question() {
    let (_t, mut app, gate) = held();
    // Del on the panel is the user's binding, not a preset's
    let cfg = config_with("[keys.bind]\ndelete = [\"F8\", \"Delete\"]\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    settled(&mut app);
    press(&mut app, KeyCode::Delete);
    assert!(cancelling(&app));
    gate.release();
    // a plain terminal sends the repeats as presses
    let mut wait = 600;
    while app.job.is_some() {
        advance(wait);
        wait = 100;
        app.tick();
        press(&mut app, KeyCode::Delete);
        std::thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..5 {
        advance(100);
        app.tick();
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.job_window(), None);
        assert!(app.dialog.is_none(), "the file under the cursor is safe");
    }
    // let go and pressed again, it is a key like any other
    advance(2000);
    press(&mut app, KeyCode::Delete);
    assert!(app.dialog.is_some());
}

#[test]
fn del_let_go_where_releases_are_told_is_a_new_press_at_once() {
    let (_t, mut app, gate) = held();
    let cfg = config_with("[keys.bind]\ndelete = [\"F8\", \"Delete\"]\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    settled(&mut app);
    press(&mut app, KeyCode::Delete);
    assert!(cancelling(&app));
    app.handle_event(Event::Key(KeyEvent::new_with_kind(
        KeyCode::Delete,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    )));
    end(&mut app, &gate);
    assert_eq!(app.job_window(), None);
    advance(100);
    press(&mut app, KeyCode::Delete);
    assert!(app.dialog.is_some(), "not swallowed as a repeat");
}

#[test]
fn what_waits_behind_the_window_is_named_in_it() {
    let (_t, mut app, gate) = held();
    settled(&mut app);
    let text = draw_text(&mut app, 80, 24);
    assert!(!text.contains("창 뒤에서"), "{text}");
    app.stranded_waiting
        .push(("원인".into(), vec![("a".into(), "b".into())]));
    let (_tx, rx) = std::sync::mpsc::channel();
    app.start.config = Some(rx);
    let text = draw_text(&mut app, 80, 24);
    for want in [
        "창 뒤에서 기다림: ",
        "이름 바꾸기 실패 알림",
        "늦게 읽은 설정",
        "Esc로 숨기면 보임",
    ] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    // hidden, it shows
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(app.stranded_waiting.is_empty());
    end(&mut app, &gate);
}

#[test]
fn hangul_jamo_are_the_windows_letters() {
    let (_t, mut app, gate) = held();
    app.settings.hangul_notice = true;
    settled(&mut app);
    let sink = app.job.as_ref().unwrap().handle.lines();
    for i in 0..100 {
        sink.push(
            crate::job_window::Mark::Done,
            Path::new(&format!("n{i:03}")),
        );
    }
    advance(200);
    app.tick();
    press(&mut app, KeyCode::PageUp);
    draw_text(&mut app, 80, 24);
    press(&mut app, KeyCode::Char('ㅎ'));
    assert!(app.hangul_notice.is_none());
    assert!(draw_text(&mut app, 80, 24).contains("n099"), "G follows");
    press(&mut app, KeyCode::Char('ㅂ'));
    assert_eq!(app.job_window(), None, "q hides");
    leader_w(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('ㅈ'));
    assert!(app.job_list.is_some(), "w lists");
    press(&mut app, KeyCode::Enter);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('ㅌ'));
    assert!(cancelling(&app), "x cancels");
    assert!(app.hangul_notice.is_none());
    end(&mut app, &gate);
}
