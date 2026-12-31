//! HDIR-334: a job's question opens by itself once the user pauses, and the
//! status line says how to get to it when it cannot.

use super::*;
use crate::fail_box::Failure;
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
    // (one base for all threads, so it may be older than the app of a later
    // test, whose own clock begins as it is made: hours ahead of that)
    let base = BASE.get_or_init(|| Instant::now() + Duration::from_secs(36_000));
    *base + Duration::from_millis(NOW_MS.with(Cell::get))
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

/// The question is off the screen, unanswered, and its job goes on waiting.
fn assert_waits(app: &mut App) {
    app.tick();
    assert!(app.dialog.is_none() && app.pending_conflict.is_some());
    assert!(!app.job.as_ref().unwrap().cancelling, "not cancelled");
    assert!(app.ask_notice().is_some_and(|n| n.ends_with("\\ w")));
}

fn open_from_the_list(app: &mut App) {
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('w'));
    press(app, KeyCode::Enter);
    assert!(conflict_open(app));
}

fn selected(app: &App) -> String {
    match &app.dialog.as_ref().expect("a question").0 {
        Dialog::Choice {
            options, selected, ..
        } => options[*selected].clone(),
        d => panic!("{d:?}"),
    }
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
fn with_the_leader_menu_off_the_bound_key_and_the_f9_menu_are_named() {
    for (lang, want) in [
        (Lang::Ko, ": Alt+J · F9 메뉴"),
        (Lang::En, ": Alt+J · F9 menu"),
    ] {
        with_lang(lang, || {
            let (_tmp, mut app) = another_job_asks();
            app.settings.leader.keys.clear();
            let notice = app.ask_notice().unwrap();
            assert!(notice.ends_with(want), "{notice}");
            finish(&mut app);
        });
    }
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
                    ["취소(c)", "Cancel"].contains(&options[*selected].as_str()),
                    "{options:?}"
                ),
                d => panic!("{d:?}"),
            }
            let esc = if lang == Lang::Ko {
                "나중에 답하기(Esc)"
            } else {
                "Esc: answer later"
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
fn esc_only_puts_an_auto_opened_question_aside() {
    for (lang, want) in [
        (Lang::Ko, "나중에 답하기(Esc)"),
        (Lang::En, "Esc: answer later"),
    ] {
        with_lang(lang, || {
            let (tmp, mut app) = another_job_asks();
            pause(&mut app);
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains(want), "{text}");
            advance(GUARD + 1);
            press(&mut app, KeyCode::Esc);
            assert_waits(&mut app);
            // Esc again at once (a double press) does not stop the job
            press(&mut app, KeyCode::Esc);
            assert_waits(&mut app);
            pause(&mut app);
            assert!(app.dialog.is_none(), "put aside");
            assert_eq!(dst_a(&tmp), "OLD");
            finish(&mut app);
        });
    }
}

#[test]
fn esc_only_puts_a_question_opened_from_the_list_aside() {
    let (_tmp, mut app) = another_job_asks();
    open_from_the_list(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_waits(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_waits(&mut app);
    finish(&mut app);
}

#[test]
fn esc_only_puts_a_large_extraction_question_aside() {
    let (_tmp, mut app) = another_job_asks();
    app.pending_conflict = None;
    app.pending_large = Some(5 << 30);
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.pending_large.is_some());
    assert!(!app.job.as_ref().unwrap().cancelling);
    finish(&mut app);
}

#[test]
fn the_cancel_button_is_what_cancels() {
    let (tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(
        app.queue.get(2).unwrap().state,
        crate::tasks::State::Cancelled
    );
    assert_eq!(dst_a(&tmp), "OLD");
}

#[test]
fn a_letter_only_moves_the_choice_of_an_auto_opened_question() {
    let (tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('o'));
    assert!(conflict_open(&app), "o alone does not overwrite");
    assert_eq!(selected(&app), "덮어쓰기(o)");
    assert_eq!(dst_a(&tmp), "OLD");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "A");
}

#[test]
fn a_letter_only_moves_the_choice_of_a_large_extraction_question() {
    let (_tmp, mut app) = another_job_asks();
    app.pending_conflict = None;
    app.pending_large = Some(5 << 30);
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('g'));
    assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
    assert_eq!(selected(&app), "계속(g)");
    finish(&mut app);
}

#[test]
fn the_follow_up_of_an_auto_opened_question_takes_letters_the_same_way() {
    let (tmp, mut app) = another_job_asks_of(&["a.txt", "b.txt"]);
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    tick_until(&mut app, "the next one", conflict_open);
    // a double Enter: the whole guard, not a short one
    advance(GUARD - 1);
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app), "within the guard");
    advance(1100); // Enter answered the one before
    press(&mut app, KeyCode::Char('o'));
    assert!(conflict_open(&app), "o alone does not overwrite");
    advance(1100);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "OLD");
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
        "B"
    );
}

#[test]
fn a_question_opened_from_the_list_still_takes_its_letters() {
    let (tmp, mut app) = another_job_asks();
    open_from_the_list(&mut app);
    press(&mut app, KeyCode::Char('o'));
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "A");
}

#[test]
fn never_while_a_log_follow_has_the_keys() {
    let (_tmp, mut app) = another_job_asks();
    app.panels[0].cursor = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "b.txt")
        .unwrap();
    app.panel_action(Action::FollowLog);
    if !app.follow_takes_keys() {
        press(&mut app, KeyCode::Tab);
    }
    assert!(app.follow_takes_keys(), "no focus");
    pause(&mut app);
    assert!(app.dialog.is_none());
    // back on the panel the question comes
    press(&mut app, KeyCode::Tab);
    pause(&mut app);
    assert!(conflict_open(&app));
    finish(&mut app);
}

#[test]
fn the_keys_stay_in_sight_on_a_narrow_screen() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for large in [false, true] {
                let (_tmp, mut app) = another_job_asks();
                if large {
                    app.pending_conflict = None;
                    app.pending_large = Some(5 << 30);
                }
                for mode in [Mode::Classic, Mode::Dev] {
                    app.mode = mode;
                    for width in [30, 40] {
                        for msg in [None, Some("새 메시지 ".repeat(8))] {
                            app.status = msg;
                            let text = draw_text(&mut app, width, 24);
                            assert!(text.contains("\\ w"), "{width}: {text}");
                            assert!(text.contains("#2"), "{width}: {text}");
                        }
                    }
                }
                finish(&mut app);
            }
        });
    }
}

#[test]
fn under_the_failure_window_the_hint_says_to_close_it_first() {
    let (_tmp, mut app) = another_job_asks();
    app.tell_failure(Failure::new("t", "s", Vec::new()));
    assert!(app.fail_box_visible());
    let notice = app.ask_notice().unwrap();
    assert!(notice.ends_with(": Esc 후 \\ w"), "{notice}");
    // the window closes on a key once it has been seen for a moment
    draw_text(&mut app, 80, 24);
    advance(1000);
    press(&mut app, KeyCode::Esc);
    assert!(!app.fail_box_visible());
    let notice = app.ask_notice().unwrap();
    assert!(notice.ends_with(": \\ w"), "{notice}");
    finish(&mut app);
}

#[test]
fn coming_back_to_the_window_starts_the_wait_again() {
    let back: [fn(&mut App); 2] = [
        |a| {
            a.handle_event(Event::FocusGained);
        },
        App::note_return,
    ];
    for come_back in back {
        let (_tmp, mut app) = another_job_asks();
        advance(IDLE + 1);
        come_back(&mut app);
        app.tick();
        assert!(app.dialog.is_none(), "not the moment the user is back");
        pause(&mut app);
        assert!(conflict_open(&app));
        finish(&mut app);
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
    press(&mut app, KeyCode::Enter);
    // no time passes on the test's clock
    tick_until(&mut app, "the next one", conflict_open);
    advance(1100);
    press(&mut app, KeyCode::Enter);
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
    press(&mut app, KeyCode::Enter);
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

#[test]
fn a_second_enter_after_a_slow_follow_up_does_not_answer_it() {
    let (_tmp, mut app) = another_job_asks_of(&["a.txt", "b.txt"]);
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    // the next one is slow to come: a short guard would be over 150 ms
    // later, and the rule for a held key (one second) no longer applies
    advance(900);
    tick_until(&mut app, "the next one", conflict_open);
    advance(150);
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app), "within the whole guard");
    finish(&mut app);
}

#[test]
fn the_panels_esc_never_cancels_a_job_that_waits_for_an_answer() {
    let (_tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Esc); // later
    // at once, when a held key starts to repeat, and long after
    for wait in [0, 500, 30, 2000] {
        advance(wait);
        press(&mut app, KeyCode::Esc);
        assert_waits(&mut app);
    }
    open_from_the_list(&mut app);
    finish(&mut app);
}

#[test]
fn nor_one_whose_question_was_never_on_screen() {
    let (_tmp, mut app) = another_job_asks();
    app.status = Some("전에 있던 말".into());
    press(&mut app, KeyCode::Esc);
    assert_waits(&mut app);
    assert_eq!(app.status, None, "the hint has the line");
    finish(&mut app);
}

#[test]
fn the_panels_esc_still_cancels_a_job_with_no_question() {
    let (_tmp, mut app) = fixture_job();
    start_copy(&mut app, &["a.txt"]);
    // nothing has been asked: the worker's events are not even read yet
    press(&mut app, KeyCode::Esc);
    assert!(app.job.as_ref().is_some_and(|j| j.cancelling));
    wait_idle(&mut app);
}

/// Job 2 has two files to ask about; Enter has just answered the first and
/// the second question is on the screen. No time has passed since.
fn a_follow_up_after_enter() -> (TempDir, App) {
    let (tmp, mut app) = another_job_asks_of(&["a.txt", "b.txt"]);
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    tick_until(&mut app, "the next one", conflict_open);
    (tmp, app)
}

#[test]
fn a_held_enter_does_not_answer_the_next_question() {
    let (_tmp, mut app) = a_follow_up_after_enter();
    // the delay before a key repeats, then its repeats
    advance(700);
    press(&mut app, KeyCode::Enter);
    for _ in 0..60 {
        advance(30);
        press(&mut app, KeyCode::Enter);
    }
    assert!(conflict_open(&app), "still held");
    // let go, and pressed again
    advance(250);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
}

#[test]
fn a_key_repeating_fast_never_answers() {
    let (_tmp, mut app) = a_follow_up_after_enter();
    for _ in 0..170 {
        advance(30);
        press(&mut app, KeyCode::Enter);
    }
    assert!(conflict_open(&app), "five seconds of it");
    finish(&mut app);
}

#[test]
fn someone_tapping_enter_is_ignored_once_at_most() {
    let (_tmp, mut app) = a_follow_up_after_enter();
    advance(400);
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app), "it could be the first repeat");
    advance(400);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
}

#[test]
fn the_same_key_answers_at_once_after_the_repeat_delay() {
    let (_tmp, mut app) = a_follow_up_after_enter();
    advance(800);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
}

#[test]
fn another_key_answers_the_next_question_at_the_usual_time() {
    let (_tmp, mut app) = a_follow_up_after_enter();
    advance(GUARD + 1);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    // the Cancel button, with Enter sooner than a held one would repeat
    advance(50);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(
        app.queue.get(2).unwrap().state,
        crate::tasks::State::Cancelled
    );
}

#[test]
fn a_key_the_terminal_calls_a_repeat_never_answers() {
    for opened_from_the_list in [false, true] {
        let (_tmp, mut app) = another_job_asks();
        if opened_from_the_list {
            open_from_the_list(&mut app);
        } else {
            pause(&mut app);
        }
        advance(5000);
        for code in [KeyCode::Enter, KeyCode::Char('o'), KeyCode::Esc] {
            app.handle_key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ));
            assert!(conflict_open(&app), "{code:?}");
        }
        finish(&mut app);
    }
}

fn repeat(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new_with_kind(
        code,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
}

#[test]
fn a_repeat_of_a_key_that_decides_nothing_does_what_it_does() {
    let (_tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(5000);
    repeat(&mut app, KeyCode::Right);
    assert_eq!(selected(&app), "모두 건너뛰기");
    let side = app.active;
    repeat(&mut app, KeyCode::Tab);
    assert!(app.dialog.is_none(), "not for this question");
    assert_ne!(app.active, side);
    finish(&mut app);
}

#[test]
fn an_ignored_enter_does_not_lengthen_the_wait_after_a_letter() {
    let (tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('o'));
    for wait in [100, 200] {
        advance(wait);
        press(&mut app, KeyCode::Enter);
        assert!(conflict_open(&app), "too soon");
    }
    advance(GUARD - 300);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "A");
}

#[test]
fn an_enter_right_after_a_letter_moved_the_choice_does_not_answer() {
    let (tmp, mut app) = another_job_asks();
    pause(&mut app);
    advance(GUARD + 1);
    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Enter);
    assert!(conflict_open(&app), "a stray Enter");
    assert_eq!(dst_a(&tmp), "OLD");
    advance(GUARD + 1);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(dst_a(&tmp), "A");
}

// a window beside the panel has no way to start a copy, and the key that
// moves the focus there ends "open at once": these pin that down

#[test]
fn a_tool_window_with_the_focus_does_not_start_a_copy() {
    let (_tmp, mut app) = fixture_job();
    app.panel_action(Action::DiskUsage);
    assert!(app.du_takes_keys());
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none() && app.job.is_none());
}

#[test]
fn the_focus_moved_to_a_log_follow_holds_a_confirmed_jobs_question() {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    app.panels[0].cursor = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "b.txt")
        .unwrap();
    // (nothing is copied beside a log: it opens while the job runs)
    start_copy(&mut app, &["a.txt"]);
    app.panel_action(Action::FollowLog);
    assert!(!app.follow_takes_keys(), "the panel keeps the keys");
    press(&mut app, KeyCode::Tab);
    assert!(app.follow_takes_keys());
    tick_until(&mut app, "the job asks", |a| {
        a.pending_conflict.is_some() || a.dialog.is_some()
    });
    app.tick();
    assert!(app.dialog.is_none(), "not over the follow");
    finish(&mut app);
}

const KO_BUTTONS: [&str; 5] = [
    "건너뛰기(s)",
    "모두 건너뛰기",
    "취소(c)",
    "덮어쓰기(o)",
    "모두 덮어쓰기",
];
const EN_BUTTONS: [&str; 5] = ["Skip", "Skip all", "Cancel", "Overwrite", "Overwrite all"];

/// Every button is drawn whole, in rows that read in the order of `buttons`,
/// and the arrows step through them in that order.
fn assert_buttons(app: &mut App, buttons: &[&str], start: usize, esc: &str) {
    for mode in [Mode::Classic, Mode::Dev] {
        app.mode = mode;
        for width in [40, 60, 80] {
            let text = draw_text(app, width, 24);
            let at: Vec<usize> = buttons
                .iter()
                .map(|b| {
                    let whole = format!("[ {b} ]");
                    text.find(&whole)
                        .unwrap_or_else(|| panic!("{width}: {whole}\n{text}"))
                })
                .collect();
            assert!(at.is_sorted(), "{width}: {at:?}\n{text}");
            assert!(text.contains(esc), "{width}: {text}");
        }
    }
    for _ in 0..buttons.len() {
        press(app, KeyCode::Left);
    }
    assert_eq!(selected(app), buttons[0]);
    for want in &buttons[1..] {
        press(app, KeyCode::Right);
        assert_eq!(selected(app), *want);
    }
    for _ in start + 1..buttons.len() {
        press(app, KeyCode::Left);
    }
    assert_eq!(selected(app), buttons[start]);
}

#[test]
fn the_buttons_of_the_overwrite_question_are_whole_and_in_order() {
    for (lang, buttons, esc) in [
        (Lang::Ko, KO_BUTTONS, "나중에 답하기(Esc)"),
        (Lang::En, EN_BUTTONS, "Esc: answer later"),
    ] {
        with_lang(lang, || {
            let (_tmp, mut app) = another_job_asks();
            open_from_the_list(&mut app);
            assert_buttons(&mut app, &buttons, 0, esc);
            finish(&mut app);
        });
    }
}

/// Job 2 asks before a large extraction, and the question is on the screen.
fn asks_about_a_large_extraction() -> (TempDir, App) {
    let (tmp, mut app) = another_job_asks();
    app.pending_conflict = None;
    app.pending_large = Some(5 << 30);
    open_from_the_list_large(&mut app);
    (tmp, app)
}

fn open_from_the_list_large(app: &mut App) {
    press(app, KeyCode::Char('\\'));
    press(app, KeyCode::Char('w'));
    press(app, KeyCode::Enter);
    assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
}

#[test]
fn the_buttons_of_the_large_extraction_question_follow_the_language() {
    for (lang, buttons, esc) in [
        (Lang::Ko, ["취소(c)", "계속(g)"], "나중에 답하기(Esc)"),
        (Lang::En, ["Cancel", "Go on"], "Esc: answer later"),
    ] {
        with_lang(lang, || {
            let (_tmp, mut app) = asks_about_a_large_extraction();
            assert_buttons(&mut app, &buttons, 0, esc);
            finish(&mut app);
        });
    }
}

#[test]
fn the_letters_of_the_large_extraction_question_stay() {
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for (letter, want) in [('c', 0), ('g', 1), ('G', 1)] {
                let (_tmp, app) = asks_about_a_large_extraction();
                let mut dialog = app.dialog.as_ref().unwrap().0.clone();
                let key = KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE);
                assert_eq!(
                    dialog.handle_key(key),
                    DialogResult::Chosen(want),
                    "{letter}"
                );
                let mut app = app;
                finish(&mut app);
            }
        });
    }
}

#[test]
fn the_letters_stay_what_they_were_on_the_korean_screen() {
    with_lang(Lang::Ko, || {
        for (letter, after) in [('s', "OLD"), ('o', "A"), ('c', "OLD"), ('O', "A")] {
            let (tmp, mut app) = another_job_asks();
            open_from_the_list(&mut app);
            press(&mut app, KeyCode::Char(letter));
            wait_idle(&mut app);
            assert_eq!(dst_a(&tmp), after, "{letter}");
        }
    });
}

#[test]
fn hangul_from_a_two_set_keyboard_still_gets_the_notice() {
    with_lang(Lang::Ko, || {
        for jamo in ['ㄴ', 'ㅐ', '모'] {
            let (tmp, mut app) = another_job_asks();
            open_from_the_list(&mut app);
            press(&mut app, KeyCode::Char(jamo));
            assert!(app.hangul_notice.is_some(), "{jamo}");
            assert!(conflict_open(&app), "{jamo}");
            assert_eq!(dst_a(&tmp), "OLD", "{jamo}");
            finish(&mut app);
        }
    });
}
