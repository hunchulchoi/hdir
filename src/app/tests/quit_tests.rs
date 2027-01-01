//! HDIR-337: while a job runs, quitting and updating are refused and the
//! job window says what is left.

use super::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

const HEAD: &str = "작업이 끝나면 hdir를 끝낼 수 있습니다";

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

/// Both ends of `mono_ms` on the fake clock: with the app's own epoch, later
/// than the shared base, the fake time would read 0 for a while.
fn fake_clock(app: &mut App) {
    app.mono = fake_mono;
    app.mono_epoch = fake_mono();
}

fn app_with(confirm_quit: bool) -> (TempDir, App) {
    let (tmp, mut app) = fixture();
    app.settings.confirm_quit = confirm_quit;
    fake_clock(&mut app);
    (tmp, app)
}

fn perm(app: &mut App) -> (mpsc::Sender<PermResult>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    app.perm = Some(PermJob {
        row: BesideRow {
            id: 900,
            what: "a b.txt".into(),
        },
        cancel: Arc::clone(&cancel),
        rx,
    });
    (tx, cancel)
}

type PackTx = mpsc::Sender<Result<Option<crate::archive_io::PackReport>, String>>;

fn pack(app: &mut App) -> PackTx {
    let (tx, rx) = mpsc::channel();
    app.pack = Some(PackJob {
        row: BesideRow {
            id: 901,
            what: "묶음 'x'.zip".into(),
        },
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
        dest: PathBuf::from("x.zip"),
    });
    tx
}

fn task(app: &mut App, kind: BgKind) -> mpsc::Sender<BgResult> {
    let (tx, rx) = mpsc::channel();
    app.task = Some(BgTask { rx, kind });
    tx
}

fn upload(app: &mut App) -> mpsc::Sender<UploadDone> {
    let (tx, rx) = mpsc::channel();
    app.uploads.push(Upload {
        rx,
        name: "메모 1.txt".into(),
        session: crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
            crate::testutil::fail(1, "")
        })),
        remote: PathBuf::from("/srv/메모 1.txt"),
        local: PathBuf::from("메모 1.txt"),
        abandon: Arc::new(AtomicBool::new(false)),
        edited: true,
        editor_status: String::new(),
        open_copy: false,
        hold: None,
    });
    tx
}

fn screen(app: &mut App) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..30)
        .map(|y| {
            let mut row = String::new();
            let mut skip = 0;
            for x in 0..100 {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                let s = buf[(x, y)].symbol();
                skip = s.width().saturating_sub(1);
                row.push_str(s);
            }
            row + "\n"
        })
        .collect()
}

fn hit(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    press_mods(app, code, mods);
}

fn f10(app: &mut App) {
    press(app, KeyCode::F(10));
}

fn quit_question(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::Quit { .. })))
}

fn refused(app: &mut App) -> bool {
    app.running && !quit_question(app) && screen(app).contains(HEAD)
}

/// `X` in the window, move to yes, answer it.
fn cancel_all(app: &mut App) {
    press(app, KeyCode::Char('X'));
    press(app, KeyCode::Left);
    advance(1000);
    press(app, KeyCode::Enter);
}

fn forced(app: &App) -> bool {
    matches!(
        app.dialog,
        Some((
            Dialog::Choice {
                danger: true,
                selected: 1,
                ..
            },
            PendingAction::Quit { .. }
        ))
    )
}

/// Move to "end by force", wait out the settle time, answer.
fn force(app: &mut App) {
    press(app, KeyCode::Left);
    advance(1000);
    press(app, KeyCode::Enter);
}

/// A perm change that was told to stop and hangs: the red question.
fn hung(confirm_quit: bool) -> (TempDir, App, mpsc::Sender<PermResult>) {
    let (t, mut app) = app_with(confirm_quit);
    let (tx, _cancel) = perm(&mut app);
    app.cancel_job_by_id(900);
    app.tick();
    advance(5001);
    app.tick();
    f10(&mut app);
    assert!(forced(&app));
    (t, app, tx)
}

fn tick_until(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn every_quit_key_is_refused_while_a_job_runs() {
    let keys = [
        (KeyCode::F(10), KeyModifiers::NONE),
        (KeyCode::Char('q'), KeyModifiers::NONE),
        (KeyCode::Char('0'), KeyModifiers::ALT),
        (KeyCode::F(10), KeyModifiers::SHIFT),
        (KeyCode::Char('x'), KeyModifiers::CONTROL),
    ];
    for confirm_quit in [false, true] {
        for (k, m) in keys {
            let (_t, mut app) = app_with(confirm_quit);
            let (_tx, cancel) = perm(&mut app);
            hit(&mut app, k, m);
            assert!(refused(&mut app), "{k:?} confirm={confirm_quit}");
            // neither the old second key nor `y` gets out
            hit(&mut app, k, m);
            press(&mut app, KeyCode::Char('y'));
            press(&mut app, KeyCode::Enter);
            assert!(app.running, "{k:?}");
            assert!(
                !cancel.load(Ordering::Relaxed),
                "nothing is stopped unasked"
            );
        }
    }
}

#[test]
fn the_trash_view_the_palette_and_the_menu_are_refused_too() {
    let (_t, mut app) = app_with(false);
    let _tx = perm(&mut app);
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    hit(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
    assert!(refused(&mut app), "trash view");
    for action in [Action::Quit, Action::QuitNoCd] {
        let (_t, mut app) = app_with(false);
        let _tx = perm(&mut app);
        app.panel_action(action);
        assert!(refused(&mut app), "{action:?}: menu / palette / leader");
    }
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = app_with(false);
        app.palette_paste_gap = Duration::ZERO;
        app.palette_settle = Duration::ZERO;
        let _tx = perm(&mut app);
        app.panel_action(Action::CommandPalette);
        for c in "Quit".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.running && app.palette.is_none() && !quit_question(&app));
        assert!(screen(&mut app).contains("after the jobs finish"));
    });
}

#[test]
fn every_cutting_job_is_named_in_the_window() {
    let named = |app: &mut App, want: &str| {
        f10(app);
        assert!(refused(app), "{want}");
        let shot = screen(app);
        assert!(shot.contains(want), "{want}: {shot}");
    };
    let (_t, mut app) = app_with(false);
    let _a = perm(&mut app);
    let _b = pack(&mut app);
    let _c = upload(&mut app);
    named(&mut app, "권한·링크 a b.txt");
    let shot = screen(&mut app);
    assert!(shot.contains("압축 묶음 'x'.zip"), "{shot}");
    assert!(shot.contains("원격 업로드 메모 1.txt"), "{shot}");
    for (kind, want) in [
        (BgKind::Undo, "되돌리기"),
        (BgKind::TrashPurge { panel: 0 }, "휴지통 비우기"),
        (BgKind::TrashRestore { panel: 0 }, "휴지통 복원"),
        (
            BgKind::RemoteDelete {
                stop: Default::default(),
                panel: 0,
                cwd: PathBuf::new(),
                paths: vec![],
            },
            "원격 삭제",
        ),
    ] {
        let (_t, mut app) = app_with(false);
        let _tx = task(&mut app, kind);
        named(&mut app, want);
    }
}

#[test]
fn waiting_jobs_are_named_too() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    app.dialog = None;
    app.pending_conflict = None;
    app.ask_open = None;
    focus_and_copy(&mut app, "b.txt");
    assert_eq!(app.queue.waiting(), 1);
    f10(&mut app);
    assert!(refused(&mut app));
    let shot = screen(&mut app);
    assert!(
        shot.contains("#1 복사") && shot.contains("#2 복사"),
        "{shot}"
    );
    assert!(shot.contains("대기"), "{shot}");
    app.job.as_ref().unwrap().handle.cancel();
}

fn focus_and_copy(app: &mut App, name: &str) {
    let i = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap();
    app.panels[0].cursor = i;
    press(app, KeyCode::F(5));
    press(app, KeyCode::Enter);
}

#[test]
fn work_that_loses_nothing_does_not_block() {
    for confirm_quit in [false, true] {
        for what in ["reload", "list", "checksum"] {
            let (_t, mut app) = app_with(confirm_quit);
            let (_ctx, crx) = mpsc::channel();
            let _tx = match what {
                "reload" => Some(task(&mut app, BgKind::ConfigReload)),
                "list" => Some(task(&mut app, BgKind::TrashList { panel: 0 })),
                _ => {
                    app.checksum = Some(ChecksumJob {
                        row: BesideRow::default(),
                        cancel: Arc::new(AtomicBool::new(false)),
                        rx: crx,
                    });
                    None
                }
            };
            f10(&mut app);
            assert!(!screen(&mut app).contains(HEAD), "{what}");
            if confirm_quit {
                assert!(quit_question(&app), "{what}: the plain question");
                press(&mut app, KeyCode::Enter);
            }
            assert!(!app.running, "{what} {confirm_quit}");
        }
    }
}

#[test]
fn the_close_button_is_refused_every_time() {
    for confirm_quit in [false, true] {
        let (_t, mut app) = app_with(confirm_quit);
        let _tx = perm(&mut app);
        for _ in 0..3 {
            app.request_quit();
            assert!(refused(&mut app), "{confirm_quit}");
        }
    }
}

#[test]
fn a_close_over_an_input_keeps_what_was_typed() {
    for open in ["dialog", "command line", "filter"] {
        let (_t, mut app) = app_with(false);
        let _tx = perm(&mut app);
        match open {
            "dialog" => press(&mut app, KeyCode::F(7)),
            "command line" => {
                app.set_mode(crate::config::Mode::Dev);
                press(&mut app, KeyCode::Char(':'));
            }
            _ => app.open_filter(),
        }
        press(&mut app, KeyCode::Char('새'));
        let typed = |app: &App| {
            (
                app.dialog.clone(),
                app.cmdline.clone(),
                app.filter_input.clone(),
            )
        };
        let before = typed(&app);
        app.request_quit();
        assert!(refused(&mut app), "{open}");
        press(&mut app, KeyCode::Down);
        assert!(
            refused(&mut app),
            "{open}: it stays until the window is closed"
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(typed(&app), before, "{open}");
        assert!(app.running && !screen(&mut app).contains(HEAD), "{open}");
    }
}

#[test]
fn a_job_that_starts_while_the_question_is_open_takes_it_back() {
    // seen by the tick
    let (_t, mut app) = app_with(true);
    f10(&mut app);
    assert!(quit_question(&app));
    let _tx = perm(&mut app);
    app.tick();
    assert!(refused(&mut app));
    // answered before any tick, by each way there is
    for answer in ["enter", "y", "f10", "close"] {
        let (_t, mut app) = app_with(true);
        f10(&mut app);
        let _tx = perm(&mut app);
        match answer {
            "enter" => press(&mut app, KeyCode::Enter),
            "y" => press(&mut app, KeyCode::Char('y')),
            "f10" => f10(&mut app),
            _ => app.request_quit(),
        }
        assert!(refused(&mut app), "{answer}");
    }
}

#[test]
fn cancel_all_asks_once_and_keeps_going_by_default() {
    let (_t, mut app) = app_with(false);
    let (_tx, cancel) = perm(&mut app);
    f10(&mut app);
    press(&mut app, KeyCode::Char('X'));
    assert!(app.dialog.is_some(), "it asks");
    advance(1000);
    press(&mut app, KeyCode::Enter);
    assert!(!cancel.load(Ordering::Relaxed), "keep going");
    assert!(refused(&mut app) && app.dialog.is_none());
}

#[test]
fn cancel_all_stops_the_jobs_and_quits_with_the_keys_cd_choice() {
    for (mods, cd) in [(KeyModifiers::NONE, true), (KeyModifiers::SHIFT, false)] {
        let (_t, mut app) = app_with(true);
        let (tx, cancel) = perm(&mut app);
        hit(&mut app, KeyCode::F(10), mods);
        cancel_all(&mut app);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(app.running, "waits for it to stop");
        tx.send(Ok(PermEnd::Cancelled("chmod: 1".into()))).unwrap();
        app.tick();
        assert!(!app.running);
        assert_eq!(app.cd_on_exit, cd);
    }
}

#[test]
fn cancel_all_drops_the_waiting_jobs() {
    let (tmp, mut app) = fixture_job();
    fake_clock(&mut app);
    start_conflict(&mut app, &tmp);
    app.dialog = None;
    app.pending_conflict = None;
    app.ask_open = None;
    focus_and_copy(&mut app, "b.txt");
    f10(&mut app);
    assert!(refused(&mut app));
    cancel_all(&mut app);
    assert_eq!(app.queue.waiting(), 0);
    tick_until(&mut app, "quit", |a| !a.running);
    assert!(!tmp.path().join("dst/b.txt").exists(), "never started");
}

#[test]
fn after_five_seconds_the_red_question_comes() {
    for kind in ["cancelled", "cannot cancel"] {
        let (_t, mut app) = app_with(false);
        let _a = (kind == "cancelled").then(|| perm(&mut app));
        let _b = (kind != "cancelled").then(|| task(&mut app, BgKind::Undo));
        f10(&mut app);
        if kind != "cancelled" {
            assert!(screen(&mut app).contains("취소할 수 없음"));
        }
        cancel_all(&mut app);
        app.tick();
        advance(4999);
        app.tick();
        assert!(refused(&mut app), "{kind}: still blocking");
        advance(2);
        app.tick();
        assert!(app.running && forced(&app), "{kind}: Cancel is the default");
        assert!(!screen(&mut app).contains(HEAD));
        advance(1000);
        press(&mut app, KeyCode::Enter);
        assert!(app.running && app.dialog.is_none(), "{kind}: cancelled");
        f10(&mut app);
        force(&mut app);
        assert!(!app.running, "{kind}: the way out");
    }
}

#[test]
fn a_single_cancel_that_hangs_gives_the_red_question_on_the_next_quit() {
    let (_t, mut app) = app_with(false);
    let _tx = perm(&mut app);
    app.cancel_job_by_id(900);
    app.tick();
    f10(&mut app);
    assert!(refused(&mut app));
    press(&mut app, KeyCode::Esc);
    advance(5001);
    app.tick();
    assert!(app.dialog.is_none(), "nobody asked to quit: no question");
    f10(&mut app);
    assert!(quit_question(&app));
    // a job that starts now is not one that hangs
    let _new = pack(&mut app);
    app.tick();
    assert!(refused(&mut app));
}

#[test]
fn esc_takes_back_the_wish_to_quit() {
    let (_t, mut app) = app_with(false);
    let (tx, _cancel) = perm(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    press(&mut app, KeyCode::Esc);
    tx.send(Ok(PermEnd::Cancelled("x".into()))).unwrap();
    app.tick();
    assert!(app.running);
}

#[test]
fn the_window_closes_when_the_jobs_end_and_does_not_quit_by_itself() {
    let (_t, mut app) = app_with(false);
    let (tx, _cancel) = perm(&mut app);
    f10(&mut app);
    tx.send(Ok(PermEnd::Done("ok".into()))).unwrap();
    app.tick();
    assert!(app.running && !screen(&mut app).contains(HEAD));
    assert!(
        app.status
            .as_deref()
            .is_some_and(|s| s.contains("끝낼 수 있음"))
    );
    f10(&mut app);
    assert!(!app.running);
}

#[test]
fn a_job_that_waits_on_a_question_shows_it_at_once() {
    for close in [false, true] {
        let (tmp, mut app) = fixture_job();
        app.settings.confirm_quit = false;
        start_conflict(&mut app, &tmp);
        app.question_back_to_waiting();
        app.ask_put_aside = true;
        if close {
            app.request_quit();
        } else {
            f10(&mut app);
        }
        assert!(app.running);
        assert!(
            matches!(app.dialog, Some((_, PendingAction::Conflict))),
            "close={close}"
        );
        // "later" goes back to the window
        press(&mut app, KeyCode::Esc);
        assert!(refused(&mut app), "close={close}");
        app.job.as_ref().unwrap().handle.cancel();
    }
}

#[test]
fn the_job_window_has_the_cancel_all_key() {
    let (tmp, mut app) = fixture_job();
    fake_clock(&mut app);
    start_conflict(&mut app, &tmp);
    app.dialog = None;
    app.pending_conflict = None;
    app.ask_open = None;
    app.job_window_after = Some(Duration::ZERO);
    assert!(app.show_job_window(1));
    let shot = screen(&mut app);
    assert!(shot.contains("X 모두 취소하고 끝내기"), "{shot}");
    cancel_all(&mut app);
    tick_until(&mut app, "quit", |a| !a.running);
}

#[test]
fn a_signal_quits_whatever_runs() {
    let (_t, mut app) = app_with(true);
    let (_a, cancel) = perm(&mut app);
    let _b = pack(&mut app);
    let _c = upload(&mut app);
    let _d = task(&mut app, BgKind::Undo);
    f10(&mut app);
    app.terminate();
    assert!(!app.running && !app.cd_on_exit);
    assert!(cancel.load(Ordering::Relaxed));
    assert!(app.dialog.is_none() && !screen(&mut app).contains(HEAD));
}

#[test]
fn a_quit_key_in_the_job_window_is_refused_too() {
    for mods in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        let (tmp, mut app) = fixture_job();
        fake_clock(&mut app);
        start_conflict(&mut app, &tmp);
        app.dialog = None;
        app.pending_conflict = None;
        app.ask_open = None;
        app.job_window_after = Some(Duration::ZERO);
        assert!(app.show_job_window(1));
        hit(&mut app, KeyCode::F(10), mods);
        assert!(refused(&mut app), "{mods:?}");
        app.job.as_ref().unwrap().handle.cancel();
    }
}

#[test]
fn the_window_keys_work_with_korean_input_on() {
    let (_t, mut app) = app_with(false);
    let (_tx, cancel) = perm(&mut app);
    f10(&mut app);
    // the key of `x` asks about all, as `X` does, and stops nothing unasked
    press(&mut app, KeyCode::Char('ㅌ'));
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::CancelAllQuit { .. }))
    ));
    assert!(!cancel.load(Ordering::Relaxed));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('ㅈ'));
    assert!(app.job_list.is_some(), "the key of `w`");
}

#[test]
fn a_quit_key_over_a_jobs_question_leaves_it_up_unanswered() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    f10(&mut app);
    assert!(app.running);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    assert!(app.job.as_ref().is_some_and(|j| !j.cancelling));
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
    press(&mut app, KeyCode::Esc);
    assert!(refused(&mut app));
    app.job.as_ref().unwrap().handle.cancel();
}

#[test]
fn the_window_fits_small_screens_in_both_languages() {
    use crate::i18n::{Lang, with_lang};
    for (lang, head) in [
        (Lang::Ko, "작업이 끝나면 hdir를 끝낼 수 있습니다"),
        (Lang::En, "hdir can quit after the jobs finish"),
    ] {
        with_lang(lang, || {
            for (w, h) in [(80, 24), (40, 15)] {
                let (_t, mut app) = app_with(false);
                let _a = perm(&mut app);
                let _b = pack(&mut app);
                f10(&mut app);
                let shot = draw_text(&mut app, w, h);
                // every word of the head, the jobs and the key: what is
                // inside the box, its rows joined
                let flat: String = shot
                    .lines()
                    .skip_while(|row| !row.contains('┌'))
                    .skip(1)
                    .take_while(|row| !row.contains('└'))
                    .filter_map(|row| row.split('│').nth(1))
                    .flat_map(str::chars)
                    .filter(|c| *c != ' ')
                    .collect();
                for want in [head, "a b.txt", "x'.zip", "X ", "Esc"] {
                    let want: String = want.chars().filter(|c| *c != ' ').collect();
                    assert!(flat.contains(&want), "{w}x{h} no {want}\n{shot}");
                }
            }
        });
    }
}

#[test]
fn no_key_but_the_chosen_button_ends_hdir_by_force() {
    for confirm_quit in [false, true] {
        let (_t, mut app, _tx) = hung(confirm_quit);
        advance(1000);
        f10(&mut app);
        hit(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
        hit(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('y'));
        press(&mut app, KeyCode::Char('q'));
        assert!(app.running && forced(&app), "{confirm_quit}");
        for _ in 0..3 {
            app.request_quit();
            assert!(app.running && forced(&app), "the close button");
        }
    }
}

#[test]
fn ending_by_force_keeps_the_keys_cd_choice() {
    for (mods, cd) in [(KeyModifiers::NONE, true), (KeyModifiers::SHIFT, false)] {
        let (_t, mut app, _tx) = hung(true);
        press(&mut app, KeyCode::Esc);
        advance(1000);
        hit(&mut app, KeyCode::F(10), mods);
        force(&mut app);
        assert!(!app.running);
        assert_eq!(app.cd_on_exit, cd);
    }
}

#[test]
fn the_move_to_the_yes_button_stays_across_ticks() {
    let (_t, mut app, _tx) = hung(true);
    press(&mut app, KeyCode::Left);
    advance(1000);
    app.tick();
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
}

/// A plain question takes the red one's place when the job ends: a key on
/// its way must not answer it.
#[test]
fn a_job_that_ends_under_the_red_question_does_not_let_enter_quit() {
    let (_t, mut app, tx) = hung(true);
    app.ask_guard = Duration::from_millis(750);
    tx.send(Ok(PermEnd::Done("ok".into()))).unwrap();
    app.tick();
    assert!(quit_question(&app) && !forced(&app));
    press(&mut app, KeyCode::Enter);
    assert!(app.running);
    advance(1000);
    press(&mut app, KeyCode::Enter);
    assert!(!app.running);
}

#[test]
fn x_in_either_case_and_its_hangul_key_cancel_all_and_leave() {
    for c in ['x', 'X', 'ㅌ'] {
        let (_t, mut app) = app_with(false);
        let (tx, cancel) = perm(&mut app);
        f10(&mut app);
        press(&mut app, KeyCode::Char(c));
        assert!(
            matches!(app.dialog, Some((_, PendingAction::CancelAllQuit { .. }))),
            "{c}"
        );
        force(&mut app);
        assert!(cancel.load(Ordering::Relaxed), "{c}");
        tx.send(Ok(PermEnd::Cancelled("x".into()))).unwrap();
        app.tick();
        assert!(!app.running, "{c}");
    }
}

#[test]
fn a_cancel_key_typed_before_the_window_or_held_starts_nothing() {
    for c in ['x', 'X', 'ㅌ'] {
        for by_tick in [false, true] {
            let (_t, mut app) = app_with(true);
            app.ask_guard = Duration::from_millis(750);
            if by_tick {
                f10(&mut app);
                let _tx = perm(&mut app);
                app.tick();
                held_key(&mut app, c);
            } else {
                let _tx = perm(&mut app);
                f10(&mut app);
                held_key(&mut app, c);
            }
        }
    }
}

/// The window has just opened: `c` comes at once, then as repeats.
fn held_key(app: &mut App, c: char) {
    assert!(refused(app));
    press(app, KeyCode::Char(c));
    assert!(app.dialog.is_none(), "{c}: typed before the window");
    for _ in 0..10 {
        advance(100);
        press(app, KeyCode::Char(c));
        assert!(app.dialog.is_none(), "{c}: held");
    }
    advance(800);
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Char(c),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(app.dialog.is_none(), "{c}: a reported repeat");
    press(app, KeyCode::Char(c));
    assert!(app.dialog.is_some(), "{c}: pressed again");
}

#[test]
fn work_the_job_list_does_not_have_offers_no_list() {
    for what in ["upload", "task"] {
        let (_t, mut app) = app_with(false);
        let _up;
        let _task;
        match what {
            "upload" => _up = upload(&mut app),
            _ => _task = task(&mut app, BgKind::Undo),
        }
        f10(&mut app);
        let shot = screen(&mut app);
        assert!(refused(&mut app), "{what}");
        assert!(!shot.contains("w 작업 목록"), "{what}: {shot}");
        assert!(
            shot.contains("하나씩 취소할 수 없는 작업입니다"),
            "{what}: {shot}"
        );
        assert!(shot.contains("X를 누르세요"), "{what}: {shot}");
        press(&mut app, KeyCode::Char('w'));
        press(&mut app, KeyCode::Char('ㅈ'));
        hit(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
        assert!(app.job_list.is_none() && refused(&mut app), "{what}");
    }
}

#[test]
fn the_list_is_offered_when_one_of_the_jobs_is_on_it() {
    let (_t, mut app) = app_with(false);
    let _a = perm(&mut app);
    let _b = upload(&mut app);
    f10(&mut app);
    let shot = screen(&mut app);
    assert!(shot.contains("w 작업 목록"), "{shot}");
    assert!(!shot.contains("하나씩 취소할 수 없는"), "{shot}");
    press(&mut app, KeyCode::Char('w'));
    assert!(app.job_list.is_some());
}

/// Never released by itself: the work of a dead network drive.
struct Stuck {
    hook: std::sync::mpsc::Sender<()>,
    over: std::sync::mpsc::Sender<()>,
    fired: Arc<AtomicBool>,
}

/// Opens the gate only if the quit has not come back after a long time.
fn watchdog() -> (Stuck, mpsc::Receiver<()>) {
    let (hook, gate) = mpsc::channel::<()>();
    let (over, ended) = mpsc::channel::<()>();
    let fired = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fired);
    let release = hook.clone();
    std::thread::spawn(move || {
        if ended.recv_timeout(Duration::from_secs(120)).is_err() {
            flag.store(true, Ordering::SeqCst);
            let _ = release.send(());
        }
    });
    (Stuck { hook, over, fired }, gate)
}

#[test]
fn ending_by_force_leaves_workers_that_are_stuck() {
    let (tmp, mut app) = fixture_job();
    fake_clock(&mut app);
    let (stuck, gate) = watchdog();
    let reached = Arc::new(AtomicBool::new(false));
    let inside = Arc::clone(&reached);
    let gate = std::sync::Mutex::new(gate);
    app.copy_hook = Some(Arc::new(move |_| {
        inside.store(true, Ordering::SeqCst);
        let _ = gate.lock().unwrap().recv();
    }));
    focus_and_copy(&mut app, "a.txt");
    tick_until(&mut app, "the worker", |_| reached.load(Ordering::SeqCst));
    // and every other kind that has a worker of its own
    let _a = perm(&mut app);
    let _b = pack(&mut app);
    let _c = upload(&mut app);
    let _d = task(&mut app, BgKind::Undo);
    app.tick();
    f10(&mut app);
    assert!(refused(&mut app));
    cancel_all(&mut app);
    app.tick();
    advance(5001);
    app.tick();
    assert!(forced(&app));
    force(&mut app);
    assert!(!app.running);
    let code = crate::startup::finish(&mut app, None, Ok(()));
    drop(app);
    assert!(!stuck.fired.load(Ordering::SeqCst), "the quit hung");
    assert_eq!(code, 1, "what did not end is told");
    stuck.over.send(()).unwrap();
    stuck.hook.send(()).unwrap();
    drop(tmp);
}

/// Forced: an upload that hangs is not given its two minutes; the edited
/// copy is kept.
#[test]
fn ending_by_force_does_not_wait_minutes_for_an_upload() {
    let (_t, mut app) = app_with(false);
    let _tx = upload(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    app.tick();
    advance(5001);
    app.tick();
    force(&mut app);
    assert!(!app.running);
    let mut out = Vec::new();
    // (the wait asked for is printed; `until` ends it at once)
    let mut now = || Some(Instant::now());
    assert!(!app.quit_uploads(Duration::from_secs(600), &mut now, &mut out));
    let said = String::from_utf8(out).unwrap();
    assert!(said.contains("메모 1.txt"), "{said}");
    assert_eq!(crate::app::FORCED_UPLOAD_WAIT, Duration::from_secs(10));
    assert!(said.contains("최대 10초"), "{said}");
}

#[test]
fn both_red_questions_can_be_answered_on_a_small_screen() {
    use crate::i18n::{Lang, with_lang};
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            for (w, h) in [(80, 24), (40, 15)] {
                let (_t, mut app) = app_with(false);
                let (_a, cancel) = perm(&mut app);
                let _b = pack(&mut app);
                let _c = upload(&mut app);
                draw_text(&mut app, w, h);
                f10(&mut app);
                cancel_all(&mut app);
                assert!(cancel.load(Ordering::Relaxed), "{w}x{h}: cancel all");
                app.tick();
                advance(5001);
                app.tick();
                assert!(forced(&app), "{w}x{h}");
                app.tick();
                let shot = draw_text(&mut app, w, h);
                force(&mut app);
                assert!(!app.running, "{w}x{h}: end by force\n{shot}");
            }
        });
    }
}

/// Every kind of work that waits for the terminal, and its readiness.
fn terminal_wanted(app: &mut App) -> [bool; 5] {
    [
        app.has_pending_edit(),
        app.has_pending_shell(),
        app.has_pending_run(),
        app.has_pending_monitor(),
        app.has_pending_master(),
    ]
}

fn queue_terminal_work(app: &mut App) {
    queue_every_pending_action(app);
    app.pending_monitor = Some(MonitorJob {
        argv: vec!["top".into()],
        ..Default::default()
    });
}

#[test]
fn nothing_takes_the_terminal_over_the_window_and_esc_lets_it_go_on() {
    for window in ["refused", "cancelling", "update"] {
        let (_t, mut app) = app_with(false);
        let (_tx, _cancel) = perm(&mut app);
        queue_terminal_work(&mut app);
        match window {
            "update" => app.refuse_update(),
            _ => f10(&mut app),
        }
        if window == "cancelling" {
            cancel_all(&mut app);
        }
        assert_eq!(terminal_wanted(&mut app), [false; 5], "{window}");
        // what waits for the terminal is not what is waited for
        assert_eq!(app.blockers().len(), 1, "{window}");
        press(&mut app, KeyCode::Esc);
        assert_eq!(terminal_wanted(&mut app), [true; 5], "{window}");
    }
}

#[test]
fn work_waiting_for_the_terminal_alone_locks_nobody_in() {
    let (_t, mut app) = app_with(false);
    queue_terminal_work(&mut app);
    f10(&mut app);
    assert!(!app.running);
}

/// Asked from the job window, no refusal window under the question.
#[test]
fn nothing_takes_the_terminal_over_the_cancel_all_question() {
    let (tmp, mut app) = fixture_job();
    start_conflict(&mut app, &tmp);
    app.dialog = None;
    app.pending_conflict = None;
    app.ask_open = None;
    app.job_window_after = Some(Duration::ZERO);
    assert!(app.show_job_window(1));
    queue_terminal_work(&mut app);
    press(&mut app, KeyCode::Char('X'));
    assert!(app.dialog.is_some());
    assert_eq!(terminal_wanted(&mut app), [false; 5]);
    app.job.as_ref().unwrap().handle.cancel();
}

#[test]
fn no_job_starts_after_cancel_all() {
    let (tmp, mut app, _fake) = fixture_trash();
    fake_clock(&mut app);
    app.settings.confirm_quit = false;
    let file = tmp.path().join("남길 'a b'.txt");
    fs::write(&file, "x").unwrap();
    let (tx, _cancel) = perm(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    // a job asked for earlier comes to the queue only now
    app.queue_trash(vec![file.clone()], &[]);
    assert!(app.task.is_none(), "it does not start");
    app.tick();
    assert_eq!(app.queue.waiting(), 0, "it is dropped");
    tx.send(Ok(PermEnd::Cancelled("x".into()))).unwrap();
    app.tick();
    assert!(!app.running);
    assert!(file.exists());
}

#[test]
fn jobs_start_again_once_the_wish_to_quit_is_taken_back() {
    let (tmp, mut app, _fake) = fixture_trash();
    fake_clock(&mut app);
    app.settings.confirm_quit = false;
    let file = tmp.path().join("a b.txt");
    fs::write(&file, "x").unwrap();
    let (_tx, _cancel) = perm(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    press(&mut app, KeyCode::Esc);
    app.queue_trash(vec![file], &[]);
    assert!(app.task.is_some());
}

/// The `quit_jobs` lines for an archive that ends as `end`.
fn quit_with_pack(
    end: Option<Result<Option<crate::archive_io::PackReport>, String>>,
) -> (bool, String) {
    let (_t, mut app) = app_with(false);
    let tx = pack(&mut app);
    let _kept = match end {
        Some(end) => {
            tx.send(end).unwrap();
            Some(tx)
        }
        None => Some(tx),
    };
    app.quit(Leaving::NoCd);
    let mut out = Vec::new();
    let clean = app.quit_jobs(Duration::from_millis(100), &mut out);
    (clean, String::from_utf8(out).unwrap())
}

#[test]
fn quitting_says_how_an_archive_ended() {
    let report = |skipped| crate::archive_io::PackReport {
        bytes: 1,
        entries: 1,
        skipped,
        changed: Default::default(),
        unsure: None,
    };
    let (clean, said) = quit_with_pack(Some(Ok(Some(report(0)))));
    assert!(clean && said.is_empty(), "{said}");
    let (clean, said) = quit_with_pack(Some(Ok(Some(report(2)))));
    assert!(!clean && said.contains("건너뜀 2개"), "{said}");
    let mut part = report(0);
    part.changed = crate::archive_io::ChangedFiles {
        count: 1,
        first: "a.log".into(),
    };
    let (clean, said) = quit_with_pack(Some(Ok(Some(part))));
    assert!(
        !clean && said.contains("읽는 동안 바뀐 파일 1개 (a.log)"),
        "{said}"
    );
    let (clean, said) = quit_with_pack(Some(Ok(None)));
    assert!(clean && said.contains("압축 생성 취소됨"), "{said}");
    let (clean, said) = quit_with_pack(Some(Err("디스크 가득".into())));
    assert!(
        !clean && said.contains("압축 생성 실패: 디스크 가득"),
        "{said}"
    );
    let (clean, said) = quit_with_pack(None);
    assert!(!clean && said.contains("아직 끝나지 않음"), "{said}");
    assert!(said.contains("x.zip"), "{said}");
}

#[test]
fn an_upload_that_has_arrived_is_not_reported_as_unfinished() {
    let (_t, mut app) = app_with(false);
    let tx = upload(&mut app);
    tx.send(UploadDone {
        result: Ok(()),
        unchanged: false,
        kept: None,
    })
    .unwrap();
    let report = app.finish_uploads(Duration::ZERO, &mut || None);
    assert!(
        !report.failed && report.notes.is_empty(),
        "{:?}",
        report.notes
    );
}

#[test]
fn a_screen_too_small_for_the_window_still_has_a_line() {
    for (w, h) in [(19, 10), (40, 4)] {
        let (_t, mut app) = app_with(false);
        let _tx = perm(&mut app);
        f10(&mut app);
        let shot = draw_text(&mut app, w, h);
        assert!(
            shot.contains("작업 중") && shot.contains("Esc"),
            "{w}x{h}\n{shot}"
        );
    }
}

#[test]
fn the_red_question_names_the_longest_wait() {
    let (_t, mut app) = app_with(false);
    let _a = perm(&mut app);
    let _b = upload(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    app.tick();
    advance(5001);
    app.tick();
    assert!(forced(&app));
    let shot = screen(&mut app);
    assert!(shot.contains("끝내기까지 최대 15초"), "{shot}");
}

#[test]
fn a_job_held_back_by_the_red_question_starts_after_cancel() {
    let (tmp, mut app, _fake) = fixture_trash();
    fake_clock(&mut app);
    let file = tmp.path().join("a b.txt");
    fs::write(&file, "x").unwrap();
    let (tx, _cancel) = perm(&mut app);
    app.cancel_job_by_id(900);
    app.tick();
    advance(5001);
    app.tick();
    f10(&mut app);
    assert!(forced(&app));
    app.queue_trash(vec![file], &[]);
    assert!(app.task.is_none(), "not while the question is up");
    drop(tx);
    advance(1000);
    press(&mut app, KeyCode::Esc);
    assert!(app.task.is_some());
}

#[test]
fn no_job_starts_while_cancel_all_is_asked() {
    let (tmp, mut app) = fixture_job();
    fake_clock(&mut app);
    start_conflict(&mut app, &tmp);
    app.dialog = None;
    app.pending_conflict = None;
    app.ask_open = None;
    focus_and_copy(&mut app, "b.txt");
    f10(&mut app);
    press(&mut app, KeyCode::Char('X'));
    app.job.as_ref().unwrap().handle.cancel();
    tick_until(&mut app, "the first job ends", |a| {
        a.job.as_ref().is_none_or(|j| j.id != 1)
    });
    app.tick();
    assert!(app.job.is_none(), "not under the question");
    assert_eq!(app.queue.waiting(), 1);
    assert!(asks_cancel_all(&app));
    // "keep going": what was held back starts
    advance(1000);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 0);
    tick_until(&mut app, "the second job", |_| {
        tmp.path().join("dst/b.txt").exists()
    });
}

fn asks_cancel_all(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::CancelAllQuit { .. })))
}

fn says_new_work(app: &App) -> bool {
    matches!(
        &app.dialog,
        Some((Dialog::Choice { message, .. }, PendingAction::CancelAllQuit { .. }))
            if message.iter().any(|l| l.contains("새 작업"))
    )
}

fn pack_cancelled(app: &App) -> bool {
    app.pack
        .as_ref()
        .is_some_and(|p| p.cancel.load(Ordering::Relaxed))
}

/// The red question that "cancel all and quit" led to.
fn hung_after_cancel_all() -> (TempDir, App, mpsc::Sender<PermResult>) {
    let (t, mut app) = app_with(false);
    let (tx, _cancel) = perm(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    app.tick();
    advance(5001);
    app.tick();
    assert!(forced(&app));
    (t, app, tx)
}

#[test]
fn new_work_under_the_red_question_asks_to_cancel_all_again() {
    let (_t, mut app, perm_tx) = hung_after_cancel_all();
    let pack_tx = pack(&mut app);
    app.tick();
    assert!(app.running && says_new_work(&app));
    assert!(!pack_cancelled(&app), "nothing new is stopped unasked");
    force(&mut app);
    assert!(pack_cancelled(&app));
    pack_tx.send(Ok(None)).unwrap();
    perm_tx
        .send(Ok(PermEnd::Cancelled("chmod: 1".into())))
        .unwrap();
    tick_until(&mut app, "quit", |a| !a.running);
}

#[test]
fn force_answered_before_new_work_was_seen_asks_again_too() {
    let (_t, mut app, _tx) = hung_after_cancel_all();
    let _pack = pack(&mut app);
    force(&mut app);
    assert!(app.running && says_new_work(&app));
    assert!(!pack_cancelled(&app));
}

#[test]
fn keeping_on_after_new_work_leaves_the_refusal() {
    let (_t, mut app, _tx) = hung_after_cancel_all();
    let _pack = pack(&mut app);
    app.tick();
    advance(1000);
    press(&mut app, KeyCode::Enter);
    app.tick();
    assert!(refused(&mut app) && app.dialog.is_none());
    assert!(!pack_cancelled(&app));
}

#[test]
fn a_key_on_its_way_does_not_answer_the_question_about_new_work() {
    let (_t, mut app, _tx) = hung_after_cancel_all();
    app.ask_guard = Duration::from_millis(750);
    let _pack = pack(&mut app);
    app.tick();
    // meant for "force" on the red question; the Enter after the dialog's
    // own settle time, inside the guard
    press(&mut app, KeyCode::Left);
    advance(400);
    press(&mut app, KeyCode::Enter);
    assert!(says_new_work(&app) && !pack_cancelled(&app));
    advance(1000);
    force(&mut app);
    assert!(pack_cancelled(&app));
}

#[test]
fn a_job_queued_under_the_red_question_is_held_and_asked_about() {
    let (tmp, mut app, _fake) = fixture_trash();
    fake_clock(&mut app);
    let file = tmp.path().join("남길 'a b'.txt");
    fs::write(&file, "x").unwrap();
    let (_tx, _cancel) = perm(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    app.tick();
    advance(5001);
    app.tick();
    assert!(forced(&app));
    app.queue_trash(vec![file.clone()], &[]);
    app.tick();
    app.tick();
    assert!(says_new_work(&app));
    assert!(app.task.is_none() && app.queue.waiting() == 1);
    assert!(file.exists());
}

#[test]
fn taking_back_the_red_question_drops_the_wish_to_cancel_all() {
    let (_t, mut app, _tx) = hung_after_cancel_all();
    press(&mut app, KeyCode::Esc);
    advance(1000);
    f10(&mut app);
    assert!(forced(&app));
    let _pack = pack(&mut app);
    app.tick();
    assert!(refused(&mut app) && app.dialog.is_none());
}

#[test]
fn the_longest_wait_counts_the_settings_and_the_cwd_file() {
    let (t, mut app) = app_with(false);
    app.config_dir = Some(t.path().join("설정 'a b'"));
    app.writes_cwd_file = true;
    let _a = perm(&mut app);
    let _b = upload(&mut app);
    f10(&mut app);
    cancel_all(&mut app);
    app.tick();
    advance(5001);
    app.tick();
    assert!(forced(&app));
    // jobs 5 + uploads 10 + config folder 5.2 + cwd file 5, rounded up
    let shot = screen(&mut app);
    assert!(shot.contains("끝내기까지 최대 26초"), "{shot}");
}
