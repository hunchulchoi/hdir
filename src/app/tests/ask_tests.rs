//! HDIR-334: a job's question opens by itself once the user pauses, and the
//! status line says how to get to it when it cannot.

use super::*;
use crate::i18n::{Lang, with_lang};
use std::cell::Cell;

const GUARD: u64 = 400;
const IDLE: u64 = 1000;

thread_local! {
    static NOW_MS: Cell<u64> = const { Cell::new(0) };
}

fn advance(ms: u64) {
    NOW_MS.with(|n| n.set(n.get() + ms));
}

fn fake_mono() -> Instant {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *BASE.get_or_init(Instant::now) + Duration::from_millis(NOW_MS.with(Cell::get))
}

fn tick_until(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(30);
    while !ok(app) {
        assert!(std::time::Instant::now() < end, "timed out: {what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn start_copy(app: &mut App, names: &[&str]) {
    for name in names {
        let i = app.panels[0]
            .entries
            .iter()
            .position(|e| e.name == *name)
            .unwrap();
        app.panels[0].cursor = i;
        press(app, KeyCode::Char(' '));
    }
    press(app, KeyCode::F(5));
    press(app, KeyCode::Enter);
}

fn conflict_open(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::Conflict)))
}

/// Job 2 (a copy of `names`, which are all there already) waits for its
/// answer and nobody asked for it: job 1 held the slot while job 2 was
/// confirmed. The clocks are the test's, and no time has passed since the
/// last key.
fn another_job_asks_of(names: &[&str]) -> (TempDir, App) {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("src/first.txt"), "F").unwrap();
    for name in ["first.txt"].iter().chain(names) {
        fs::write(tmp.path().join("dst").join(name), "OLD").unwrap();
    }
    app.panels[0].reload();
    app.panels[1].reload();
    app.mono = fake_mono;
    app.ask_guard = Duration::from_millis(GUARD);
    app.ask_idle = Some(Duration::from_millis(IDLE));
    start_copy(&mut app, &["first.txt"]);
    tick_until(&mut app, "job 1 asks", conflict_open);
    app.dialog = None;
    start_copy(&mut app, names);
    app.job
        .as_ref()
        .unwrap()
        .handle
        .answer(ConflictAnswer::Skip);
    tick_until(&mut app, "job 2 asks", |a| {
        a.pending_conflict.is_some() && a.job.as_ref().is_some_and(|j| j.id == 2)
    });
    (tmp, app)
}

fn another_job_asks() -> (TempDir, App) {
    another_job_asks_of(&["a.txt"])
}

fn dst_a(tmp: &TempDir) -> String {
    fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap()
}

fn pause(app: &mut App) {
    advance(IDLE + 1);
    app.tick();
}

fn finish(app: &mut App) {
    if let Some(job) = app.job.as_ref() {
        job.handle.cancel();
    }
    app.dialog = None;
    wait_idle(app);
}

#[test]
fn another_jobs_question_opens_after_a_second_without_keys() {
    let (_tmp, mut app) = another_job_asks();
    app.tick();
    assert!(app.dialog.is_none(), "not at once");
    advance(IDLE - 1);
    app.tick();
    assert!(app.dialog.is_none(), "not before the whole wait");
    advance(1);
    app.tick();
    assert!(conflict_open(&app));
    finish(&mut app);
}

#[test]
fn it_waits_while_keys_keep_coming() {
    let (_tmp, mut app) = another_job_asks();
    for _ in 0..5 {
        advance(IDLE - 100);
        press(&mut app, KeyCode::Down);
        app.tick();
        assert!(app.dialog.is_none(), "keys are still coming");
    }
    pause(&mut app);
    assert!(conflict_open(&app));
    finish(&mut app);
}

#[test]
fn a_paste_counts_as_a_key() {
    let (_tmp, mut app) = another_job_asks();
    advance(IDLE - 100);
    app.handle_event(Event::Paste("x".into()));
    advance(200);
    app.tick();
    assert!(app.dialog.is_none());
    finish(&mut app);
}

#[test]
fn never_over_an_input_and_the_status_line_says_how_to_get_there() {
    with_lang(Lang::Ko, || {
        let (_tmp, mut app) = another_job_asks();
        press(&mut app, KeyCode::F(7));
        pause(&mut app);
        assert!(matches!(app.dialog, Some((_, PendingAction::Mkdir { .. }))));
        let text = draw_text(&mut app, 80, 24);
        assert!(
            text.contains("작업 #2가 덮어쓸지 묻고 있음: Esc 후 \\ w"),
            "{text}"
        );
        assert!(
            !text.contains("Alt+J") && !text.contains("F9 메뉴"),
            "{text}"
        );
        press(&mut app, KeyCode::Esc);
        app.tick();
        assert!(app.dialog.is_none(), "Esc was a key: the wait starts again");
        pause(&mut app);
        assert!(conflict_open(&app));
        finish(&mut app);
    });
}

#[test]
fn never_under_the_leader_menu() {
    let (_tmp, mut app) = another_job_asks();
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_some());
    pause(&mut app);
    assert!(app.dialog.is_none() && app.leader.is_some());
    press(&mut app, KeyCode::Esc);
    pause(&mut app);
    assert!(conflict_open(&app));
    finish(&mut app);
}

#[test]
fn the_hint_on_a_plain_panel_is_the_leader_key_in_both_languages() {
    for (lang, want) in [
        (Lang::Ko, "작업 #2가 덮어쓸지 묻고 있음: \\ w"),
        (Lang::En, "Job #2 asks whether to overwrite: \\ w"),
    ] {
        with_lang(lang, || {
            let (_tmp, mut app) = another_job_asks();
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains(want), "{text}");
            finish(&mut app);
        });
    }
}

#[test]
fn a_users_own_leader_key_shows_in_the_hint() {
    let (_tmp, mut app) = another_job_asks();
    let cfg = config_with("[keys]\nleader_key = \";\"\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    let notice = app.ask_notice().unwrap();
    assert!(notice.ends_with(": ; w"), "{notice}");
    finish(&mut app);
}

#[test]
fn with_the_leader_menu_off_the_bound_key_is_named() {
    let (_tmp, mut app) = another_job_asks();
    let cfg = config_with("[keys]\nleader_key = \"none\"\n");
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    let notice = app.ask_notice().unwrap();
    assert!(notice.ends_with(": Alt+J"), "{notice}");
    finish(&mut app);
}

#[test]
fn a_large_extraction_has_its_own_wording() {
    for (lang, want) in [
        (Lang::Ko, "작업 #2가 큰 압축을 풀지 묻고 있음: \\ w"),
        (
            Lang::En,
            "Job #2 asks whether to extract a large archive: \\ w",
        ),
    ] {
        with_lang(lang, || {
            let (_tmp, mut app) = another_job_asks();
            app.pending_conflict = None;
            app.pending_large = Some(5 << 30);
            assert_eq!(app.ask_notice().as_deref(), Some(want));
            pause(&mut app);
            assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Choice {
                    options, selected, ..
                } => assert!(
                    ["취소", "Cancel"].contains(&options[*selected].as_str()),
                    "{options:?}"
                ),
                d => panic!("{d:?}"),
            }
            let esc = if lang == Lang::Ko {
                "Esc: 이 작업 취소"
            } else {
                "Esc: cancel this job"
            };
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains(esc), "{text}");
            finish(&mut app);
        });
    }
}

#[test]
fn keys_typed_ahead_are_swallowed_for_the_whole_guard_then_enter_skips() {
    let (tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD - 1);
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app), "within the guard");
    advance(GUARD - 1);
    press(&mut app, KeyCode::Char('o'));
    assert!(conflict_open(&app), "the swallowed key restarted it");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "OLD", "the default is Skip");
}

#[test]
fn the_question_says_that_esc_cancels_the_job_and_it_does() {
    for (lang, want) in [
        (Lang::Ko, "Esc: 이 작업 취소"),
        (Lang::En, "Esc: cancel this job"),
    ] {
        with_lang(lang, || {
            let (tmp, mut app) = another_job_asks();
            pause(&mut app);
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains(want), "{text}");
            advance(GUARD + 1);
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
            assert_eq!(
                app.queue.get(2).unwrap().state,
                crate::tasks::State::Cancelled
            );
            assert_eq!(dst_a(&tmp), "OLD");
        });
    }
}

#[test]
fn a_question_put_aside_is_not_opened_again_by_itself() {
    let (_tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Down); // not for the question
    assert!(app.dialog.is_none());
    for _ in 0..3 {
        pause(&mut app);
    }
    assert!(app.dialog.is_none(), "the user is looking around");
    assert!(app.ask_notice().is_some_and(|n| n.ends_with(": \\ w")));
    // the way the hint says
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('w'));
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app));
    finish(&mut app);
}

#[test]
fn the_next_question_of_an_answered_job_follows_at_once() {
    let (tmp, mut app) = another_job_asks_of(&["a.txt", "b.txt"]);
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('s'));
    // no time passes on the test's clock
    tick_until(&mut app, "the next one", conflict_open);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('s'));
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "OLD");
}

#[test]
fn the_row_that_waits_in_the_job_list_says_that_enter_answers() {
    for (lang, want) in [(Lang::Ko, "Enter: 답하기"), (Lang::En, "Enter: answer")] {
        with_lang(lang, || {
            let (_tmp, mut app) = another_job_asks();
            press(&mut app, KeyCode::Char('\\'));
            press(&mut app, KeyCode::Char('w'));
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains(want), "{text}");
            let notice = app.ask_notice().unwrap();
            assert!(!notice.contains("Esc"), "{notice}");
            finish(&mut app);
        });
    }
}

#[test]
fn the_program_waits_one_second() {
    let tmp = tempfile::tempdir().unwrap();
    let args = vec![tmp.path().as_os_str().to_owned()];
    let crate::startup::Prepared::Run(launch) = crate::startup::prepare(args, false) else {
        panic!("expected Run");
    };
    assert_eq!(launch.app.ask_idle, Some(Duration::from_secs(1)));
}

#[test]
fn a_click_counts_as_a_key() {
    use crossterm::event::{MouseButton, MouseEvent};
    let (_tmp, mut app) = another_job_asks();
    advance(IDLE - 100);
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 3,
        modifiers: KeyModifiers::NONE,
    }));
    advance(200);
    app.tick();
    assert!(app.dialog.is_none());
    finish(&mut app);
}

#[test]
fn a_key_already_on_its_way_does_not_put_the_question_aside_for_good() {
    let (_tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD - 1);
    press(&mut app, KeyCode::Down); // typed before it could be read
    assert!(app.dialog.is_none(), "it gets out of the way");
    pause(&mut app);
    assert!(conflict_open(&app), "and comes back");
    finish(&mut app);
}

#[test]
fn a_question_that_opens_after_a_pause_has_the_whole_guard() {
    let (_tmp, mut app) = another_job_asks_of(&["a.txt", "b.txt"]);
    // shorter than the time in which a follow-up gets the short guard
    app.ask_idle = Some(Duration::from_millis(100));
    advance(101);
    app.tick();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('s'));
    press(&mut app, KeyCode::Down); // the next one is no longer expected
    tick_until(&mut app, "the next conflict", |a| {
        a.pending_conflict.is_some()
    });
    advance(101);
    app.tick();
    assert!(conflict_open(&app));
    advance(GUARD - 1);
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app), "within the whole guard");
    finish(&mut app);
}
