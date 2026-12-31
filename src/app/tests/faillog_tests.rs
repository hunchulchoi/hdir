//! HDIR-342: the window of the failure log. Only temporary folders are read
//! or written.

use super::job_window::{advance, fake_mono, tick_until};
use super::*;
use crate::clipboard::{ClipRunner, OsCommand, Platform};
use crate::failure_log::{self, Entry};
use crate::i18n::{Lang, with_lang};
use crate::toolwin::Kind;

#[derive(Default)]
struct Clip(std::sync::Mutex<Vec<String>>);

impl ClipRunner for Clip {
    fn run(&self, _: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        let text = String::from_utf8_lossy(&stdin).into_owned();
        self.0.lock().unwrap().push(text);
        Ok(())
    }
}

struct Env {
    _src: TempDir,
    cfg: TempDir,
    clip: Arc<Clip>,
    app: App,
}

fn entry(n: usize, title: &str, why: &str) -> Entry {
    Entry {
        at: format!("2026-12-2{n}T1{n}:0{n}:00+09:00"),
        version: "0.1.19".into(),
        program: "hdir".into(),
        title: title.into(),
        summary: format!("요약 {n}"),
        details: vec![why.into(), format!("둘째 줄 {n}")],
        note: None,
        server: None,
    }
}

fn three() -> [Entry; 3] {
    [
        entry(1, "복사 실패", "a b's \"한글\".txt: Permission denied"),
        entry(2, "삭제 실패", "old.log: busy"),
        entry(3, "서버 연결 실패", "prod: timed out"),
    ]
}

fn env_with(entries: &[Entry]) -> Env {
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("a.txt"), "A").unwrap();
    let cfg = tempfile::tempdir().unwrap();
    for e in entries {
        failure_log::append(cfg.path(), e).unwrap();
    }
    let mut app = App::new(src.path().to_path_buf(), src.path().to_path_buf());
    app.config_dir = Some(cfg.path().to_path_buf());
    app.mono = fake_mono;
    let clip = Arc::new(Clip::default());
    app.clip_runner = clip.clone();
    app.clip_env.os = crate::clipboard::os_commands(Platform::Mac, false, false, |_| true);
    app.palette_settle = Duration::ZERO;
    app.palette_paste_gap = Duration::ZERO;
    Env {
        _src: src,
        cfg,
        clip,
        app,
    }
}

fn settle(app: &mut App) {
    tick_until(app, "the log is read", |a| {
        !a.faillog.as_ref().is_some_and(|p| p.loading())
    });
}

fn open(entries: &[Entry], w: u16, h: u16) -> Env {
    let mut e = env_with(entries);
    draw_text(&mut e.app, w, h);
    e.app.panel_action(Action::FailureLog);
    settle(&mut e.app);
    assert_eq!(e.app.tool_window(), Some(Kind::FailureLog));
    e
}

fn screen(e: &mut Env) -> String {
    draw_text(&mut e.app, 120, 40)
}

fn copied(e: &mut Env, n: usize) -> String {
    let clip = e.clip.clone();
    tick_until(&mut e.app, "copied", |_| clip.0.lock().unwrap().len() >= n);
    let all = e.clip.0.lock().unwrap();
    all[n - 1].clone()
}

fn left(e: &Env) -> Vec<String> {
    failure_log::read(e.cfg.path())
        .into_iter()
        .map(|e| e.title)
        .collect()
}

#[test]
fn faillog_lists_the_newest_first_at_each_size() {
    with_lang(Lang::Ko, || {
        for (w, h) in [(120, 40), (80, 24), (40, 15)] {
            let mut e = open(&three(), w, h);
            let text = draw_text(&mut e.app, w, h);
            let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} {w}\n{text}"));
            assert!(at("12-23 13:03") < at("12-22 12:02"), "{text}");
            assert!(at("12-22 12:02") < at("12-21 11:01"), "{text}");
            assert!(text.contains("실패 기록"), "{text}");
            assert!(text.contains("삭제 실패"), "{text}");
            if w >= 80 {
                assert!(text.contains("old.log: busy"), "{text}");
                assert!(!text.contains("둘째 줄"), "{text}");
            }
        }
    });
}

#[test]
fn faillog_enter_shows_all_of_an_entry_wrapped_and_esc_goes_back() {
    with_lang(Lang::Ko, || {
        let mut long = entry(1, "복사 실패", &format!("{}끝", "긴이름".repeat(60)));
        long.details.extend((0..40).map(|i| format!("줄 {i}")));
        long.server = Some("prod".into());
        long.note = Some("일부만 됨".into());
        let mut e = open(&[long], 160, 24);
        press(&mut e.app, KeyCode::Enter);
        let text = draw_text(&mut e.app, 160, 24);
        for s in ["2026-12-21", "hdir 0.1.19", "prod", "요약 1", "끝"] {
            assert!(text.contains(s), "{s}\n{text}");
        }
        assert!(!text.contains("일부만 됨"), "{text}");
        press(&mut e.app, KeyCode::End);
        let text = draw_text(&mut e.app, 160, 24);
        assert!(
            text.contains("줄 39") && text.contains("일부만 됨"),
            "{text}"
        );
        press(&mut e.app, KeyCode::Home);
        assert!(draw_text(&mut e.app, 160, 24).contains("2026-12-21"));
        press(&mut e.app, KeyCode::Esc);
        assert_eq!(e.app.tool_window(), Some(Kind::FailureLog));
        assert!(draw_text(&mut e.app, 160, 24).contains("12-21 11:01"));
        press(&mut e.app, KeyCode::Esc);
        assert_eq!(e.app.tool_window(), None);
    });
}

#[test]
fn faillog_y_copies_the_entry_and_capital_y_what_is_shown() {
    with_lang(Lang::Ko, || {
        let mut e = open(&three(), 120, 40);
        press(&mut e.app, KeyCode::Down);
        press(&mut e.app, KeyCode::Char('y'));
        let one = copied(&mut e, 1);
        for s in [
            "2026-12-22",
            "삭제 실패",
            "요약 2",
            "old.log: busy",
            "둘째 줄 2",
        ] {
            assert!(one.contains(s), "{s}\n{one}");
        }
        assert!(
            !one.contains("복사 실패") && !one.contains('\u{1b}'),
            "{one}"
        );
        type_text(&mut e.app, "/실패");
        press(&mut e.app, KeyCode::Enter);
        type_text(&mut e.app, "/x");
        press(&mut e.app, KeyCode::Esc);
        type_text(&mut e.app, "/한글");
        press(&mut e.app, KeyCode::Enter);
        press(&mut e.app, KeyCode::Char('Y'));
        let shown = copied(&mut e, 2);
        assert!(shown.contains("a b's \"한글\".txt"), "{shown}");
        assert!(!shown.contains("삭제 실패"), "{shown}");
        press(&mut e.app, KeyCode::Esc);
        press(&mut e.app, KeyCode::Char('Y'));
        let all = copied(&mut e, 3);
        for s in ["복사 실패", "삭제 실패", "서버 연결 실패"] {
            assert!(all.contains(s), "{s}\n{all}");
        }
    });
}

#[test]
fn faillog_text_is_harmless_on_screen_and_in_the_copy() {
    with_lang(Lang::Ko, || {
        // as another program may have written the file
        let mut bad = entry(1, "t\u{1b}[31m", "a\u{202e}b\u{7}\u{9b}");
        bad.server = Some("s\u{2066}v".into());
        let mut e = open(&[bad], 120, 40);
        let mut text = screen(&mut e);
        press(&mut e.app, KeyCode::Enter);
        text.push_str(&screen(&mut e));
        press(&mut e.app, KeyCode::Char('y'));
        text.push_str(&copied(&mut e, 1));
        for c in ['\u{1b}', '\u{202e}', '\u{2066}', '\u{7}', '\u{9b}'] {
            assert!(!text.contains(c), "{:?}\n{text}", c);
        }
        assert!(text.contains("a?b??"), "{text}");
    });
}

fn asks(e: &Env) -> bool {
    e.app.dialog.is_some()
}

#[test]
fn faillog_c_clears_all_only_after_a_red_question_that_cancels_by_default() {
    with_lang(Lang::Ko, || {
        let mut e = open(&three(), 120, 40);
        // what was typed ahead of the question does not answer it
        e.app.palette_settle = Duration::from_secs(600);
        e.app.palette_paste_gap = Duration::from_secs(600);
        press(&mut e.app, KeyCode::Char('c'));
        assert!(matches!(
            e.app.dialog,
            Some((
                Dialog::Choice {
                    danger: true,
                    selected: 1,
                    ..
                },
                _
            ))
        ));
        press(&mut e.app, KeyCode::Enter);
        assert!(asks(&e), "a queued Enter answered");
        e.app.palette_settle = Duration::ZERO;
        e.app.palette_paste_gap = Duration::ZERO;
        e.app.palette_guard_until = None;
        advance(1000);
        press(&mut e.app, KeyCode::Enter);
        assert!(!asks(&e));
        settle(&mut e.app);
        assert_eq!(left(&e).len(), 3, "Cancel is the default");
        press(&mut e.app, KeyCode::Char('c'));
        advance(1000);
        press(&mut e.app, KeyCode::Left);
        advance(1000);
        // one more failure came while the question was up
        failure_log::append(e.cfg.path(), &entry(4, "새 실패", "x")).unwrap();
        press(&mut e.app, KeyCode::Enter);
        settle(&mut e.app);
        assert_eq!(left(&e), ["새 실패"], "{:?}", e.app.status);
        assert!(screen(&mut e).contains("새 실패"));
    });
}

#[test]
fn faillog_f8_removes_the_entry_under_the_cursor() {
    with_lang(Lang::Ko, || {
        for key in [KeyCode::F(8), KeyCode::Char('d'), KeyCode::Delete] {
            let mut e = open(&three(), 120, 40);
            press(&mut e.app, KeyCode::Down);
            press(&mut e.app, key);
            assert!(asks(&e), "{key:?}");
            advance(1000);
            press(&mut e.app, KeyCode::Left);
            advance(1000);
            press(&mut e.app, KeyCode::Enter);
            settle(&mut e.app);
            let said = &e.app.status;
            assert_eq!(
                left(&e),
                ["서버 연결 실패", "복사 실패"],
                "{key:?} {said:?}"
            );
            assert!(!screen(&mut e).contains("삭제 실패"), "{key:?}");
        }
    });
}

/// Not every terminal sends F8, so the letter is what the window names.
#[test]
fn faillog_d_is_named_and_asks_as_f8_does() {
    for (lang, want) in [(Lang::Ko, "d:지우기"), (Lang::En, "d:remove")] {
        with_lang(lang, || {
            for width in [80, 60] {
                let mut e = open(&three(), width, 24);
                let text = draw_text(&mut e.app, width, 24);
                assert!(text.contains(want), "{width}\n{text}");
                assert!(!text.contains("F8:"), "{width}\n{text}");
            }
            let asked = |key| {
                let mut e = open(&three(), 80, 24);
                press(&mut e.app, KeyCode::Down);
                press(&mut e.app, key);
                assert!(asks(&e), "{key:?}");
                let said = question(&e);
                // a bare Enter cancels
                advance(1000);
                press(&mut e.app, KeyCode::Enter);
                assert!(!asks(&e), "{key:?}");
                settle(&mut e.app);
                assert_eq!(left(&e).len(), 3, "{key:?}");
                said
            };
            assert_eq!(asked(KeyCode::Char('d')), asked(KeyCode::F(8)));
        });
    }
}

#[test]
fn faillog_d_in_the_filter_is_text() {
    with_lang(Lang::Ko, || {
        let mut e = open(&three(), 80, 24);
        press(&mut e.app, KeyCode::Char('/'));
        press(&mut e.app, KeyCode::Char('d'));
        assert!(!asks(&e));
        assert_eq!(e.app.faillog.as_ref().unwrap().filter(), "d");
        assert_eq!(left(&e).len(), 3);
    });
}

#[test]
fn faillog_r_reads_again() {
    with_lang(Lang::Ko, || {
        let mut e = open(&three(), 120, 40);
        failure_log::append(e.cfg.path(), &entry(4, "새 실패", "x")).unwrap();
        assert!(!screen(&mut e).contains("새 실패"));
        press(&mut e.app, KeyCode::Char('r'));
        settle(&mut e.app);
        assert!(screen(&mut e).contains("새 실패"));
    });
}

#[test]
fn faillog_a_failure_while_open_shows_up() {
    with_lang(Lang::Ko, || {
        let mut e = open(&three(), 120, 40);
        e.app
            .tell_failure(crate::fail_box::Failure::new("방금 실패", "s", vec![]));
        settle(&mut e.app);
        assert!(screen(&mut e).contains("방금 실패"));
    });
}

#[test]
fn faillog_says_empty_off_unreadable_and_damaged() {
    with_lang(Lang::Ko, || {
        let mut e = open(&[], 120, 40);
        assert!(screen(&mut e).contains("기록된 실패가 없음"));
        press(&mut e.app, KeyCode::Char('c'));
        assert!(!asks(&e));
        press(&mut e.app, KeyCode::Char('y'));
        press(&mut e.app, KeyCode::Enter);
        assert!(e.clip.0.lock().unwrap().is_empty());

        let mut e = env_with(&three());
        e.app.settings.failure_log = false;
        for (w, h) in [(120, 40), (80, 24), (40, 15)] {
            draw_text(&mut e.app, w, h);
            if e.app.faillog.is_none() {
                e.app.panel_action(Action::FailureLog);
                settle(&mut e.app);
            }
            let text = draw_text(&mut e.app, w, h).replace(['│', ' ', '\n'], "");
            assert!(text.contains("꺼져"), "{text}");
            assert!(text.contains("failure_log=true"), "{text}");
            assert!(text.contains("12-23"), "old entries stay: {text}");
        }

        let mut e = env_with(&three());
        let path = failure_log::file(e.cfg.path());
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(b"junk \xff\n");
        fs::write(&path, bytes).unwrap();
        e.app.panel_action(Action::FailureLog);
        settle(&mut e.app);
        let text = screen(&mut e);
        assert!(text.contains("읽을 수 없는 줄 1개"), "{text}");
        assert!(text.contains("12-23"), "{text}");

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        press(&mut e.app, KeyCode::Char('r'));
        settle(&mut e.app);
        let text = screen(&mut e);
        assert!(text.contains("읽을 수 없음"), "{text}");
    });
}

#[test]
fn faillog_letter_keys_under_hangul_say_so_and_type_in_the_filter() {
    with_lang(Lang::Ko, || {
        for c in ['ㅛ', 'ㅊ', 'ㄱ'] {
            let mut e = open(&three(), 120, 40);
            press(&mut e.app, KeyCode::Char(c));
            assert!(e.app.hangul_notice.is_some(), "{c}");
            assert!(!asks(&e), "{c}");
        }
        let mut e = open(&three(), 120, 40);
        type_text(&mut e.app, "/한");
        assert!(e.app.hangul_notice.is_none());
        assert_eq!(e.app.faillog.as_ref().unwrap().filter(), "한");
    });
}

#[test]
fn faillog_is_under_the_leader_menu_the_palette_and_the_f9_menu() {
    with_lang(Lang::Ko, || {
        let mut e = env_with(&three());
        draw_text(&mut e.app, 120, 40);
        type_text(&mut e.app, "\\xh");
        assert_eq!(e.app.tool_window(), Some(Kind::FailureLog));
        type_text(&mut e.app, "\\w");
        assert!(e.app.job_list.is_some());

        assert!(crate::palette::ORDER.contains(&Action::FailureLog));
        assert_eq!(Action::from_name("failure_log"), Some(Action::FailureLog));

        let mut e = env_with(&three());
        e.app.open_main_menu();
        let menu = e.app.menu.as_ref().unwrap().menu.clone();
        let at = menu
            .items
            .iter()
            .position(|i| i.starts_with("실패 기록"))
            .unwrap();
        for _ in 0..at {
            press(&mut e.app, KeyCode::Down);
        }
        press(&mut e.app, KeyCode::Enter);
        assert_eq!(e.app.tool_window(), Some(Kind::FailureLog));
    });
}

#[test]
fn faillog_the_failure_box_names_the_window_when_there_is_room() {
    with_lang(Lang::Ko, || {
        for (on, w, want) in [(true, 120, true), (false, 120, false), (true, 30, false)] {
            let mut e = env_with(&[]);
            e.app.settings.failure_log = on;
            e.app
                .tell_failure(crate::fail_box::Failure::new("t", "s", vec![]));
            assert!(e.app.flush_failure_log(Duration::from_secs(600)));
            let text = draw_text(&mut e.app, w, 40);
            assert_eq!(text.contains("\\ x h"), want, "{on} {w}\n{text}");
        }
    });
}

fn question(e: &Env) -> String {
    match &e.app.dialog {
        Some((Dialog::Choice { message, .. }, _)) => message.join("\n"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn faillog_the_questions_say_what_will_go() {
    with_lang(Lang::Ko, || {
        let many: Vec<Entry> = (0..520).map(|n| entry(1, &format!("t{n}"), "x")).collect();
        let mut e = env_with(&[]);
        let text: String = many.iter().map(failure_log::line).collect();
        fs::create_dir_all(failure_log::folder(e.cfg.path())).unwrap();
        fs::write(failure_log::file(e.cfg.path()), text).unwrap();
        e.app.panel_action(Action::FailureLog);
        settle(&mut e.app);
        press(&mut e.app, KeyCode::Char('c'));
        assert!(question(&e).contains("520"), "{}", question(&e));
        assert!(!question(&e).contains("거르기"));
        press(&mut e.app, KeyCode::Esc);
        type_text(&mut e.app, "/t1");
        press(&mut e.app, KeyCode::Enter);
        press(&mut e.app, KeyCode::Char('c'));
        let q = question(&e);
        assert!(
            q.contains("거르기와 상관없이 모두") && q.contains("520"),
            "{q}"
        );
        press(&mut e.app, KeyCode::Esc);
        press(&mut e.app, KeyCode::F(8));
        let q = question(&e);
        assert!(q.contains("12-21 11:01"), "{q}");
    });
}

fn draw_pane(pane: &mut crate::fail_view::FailPane, slow_after: Instant) -> String {
    let theme = crate::theme::builtin("mdir").unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    term.draw(|f| {
        let area = f.area();
        crate::fail_view::render(f, area, pane, &theme, "", false, slow_after)
    })
    .unwrap();
    let buf = term.backend().buffer();
    buf.content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>()
        .replace(' ', "")
}

#[test]
fn faillog_a_read_that_hangs_is_said_and_r_starts_only_a_few_more() {
    use crate::fail_view::{Change, FailPane, MAX_THREADS, SLOW_AFTER};
    with_lang(Lang::Ko, || {
        let cfg = tempfile::tempdir().unwrap();
        let threads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = || threads.load(std::sync::atomic::Ordering::SeqCst);
        let gate = Arc::new(std::sync::Mutex::new(()));
        let held = gate.lock().unwrap();
        let hang = || {
            let gate = gate.clone();
            move || drop(gate.lock())
        };
        let t0 = Instant::now();
        let mut pane = FailPane::new(Some(cfg.path().to_path_buf()), threads.clone());
        pane.load(Change::None, hang(), t0);
        assert!(!draw_pane(&mut pane, t0).contains("오래"));
        let late = t0 + SLOW_AFTER;
        assert!(draw_pane(&mut pane, late).contains("오래"));
        for n in 1..10 {
            let now = t0 + SLOW_AFTER * 2 * n;
            pane.load(Change::None, hang(), now);
        }
        assert_eq!(count(), MAX_THREADS);
        // another pane gets no more either
        let mut other = FailPane::new(Some(cfg.path().to_path_buf()), threads.clone());
        other.load(Change::None, hang(), t0);
        assert_eq!(count(), MAX_THREADS);
        drop(held);
    });
}

#[cfg(unix)]
fn fail_a_copy(dir: &Path, names: &[&str]) -> (Vec<String>, String) {
    let cfg = tempfile::tempdir().unwrap();
    let dst = dir.join("locked");
    fs::create_dir_all(&dst).unwrap();
    for n in names {
        fs::write(dir.join(n), "x").unwrap();
    }
    let mut app = App::new(dir.to_path_buf(), dst.clone());
    app.config_dir = Some(cfg.path().to_path_buf());
    draw_text(&mut app, 120, 40);
    for n in names {
        let i = app.panels[0]
            .entries
            .iter()
            .position(|x| x.name == *n)
            .unwrap();
        app.panels[0].cursor = i;
        press(&mut app, KeyCode::Char(' '));
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&dst, fs::Permissions::from_mode(0o555)).unwrap();
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    let text = draw_text(&mut app, 120, 40);
    fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(app.flush_failure_log(Duration::from_secs(600)));
    let e = failure_log::read(cfg.path()).remove(0);
    (e.details, text)
}

#[cfg(unix)]
#[test]
fn faillog_a_failed_copy_names_the_item_in_the_box_and_in_the_log() {
    with_lang(Lang::Ko, || {
        for names in [&["a b's 한글.pdf"][..], &["one.txt", "two.txt"]] {
            let t = tempfile::tempdir().unwrap();
            let (details, box_text) = fail_a_copy(t.path(), names);
            let first = names[0];
            assert!(details[0].starts_with(&format!("{first}: ")), "{details:?}");
            assert!(box_text.contains(&format!("{first}: ")), "{box_text}");
            assert!(details.last().unwrap().contains("locked"), "{details:?}");
        }
    });
}

#[test]
fn faillog_not_read_for_want_of_a_worker_is_not_said_to_be_empty() {
    use std::sync::atomic::Ordering::SeqCst;
    with_lang(Lang::Ko, || {
        let mut e = env_with(&three());
        draw_text(&mut e.app, 120, 40);
        e.app
            .faillog_threads
            .store(crate::fail_view::MAX_THREADS, SeqCst);
        e.app.panel_action(Action::FailureLog);
        e.app.tick();
        let text = screen(&mut e).replace(' ', "");
        assert!(text.contains("아직읽지못함"), "{text}");
        assert!(!text.contains("기록된실패가없음"), "{text}");
        e.app.faillog_threads.store(0, SeqCst);
        tick_until(&mut e.app, "read once a worker is free", |a| {
            a.faillog.as_ref().is_some_and(|p| p.current().is_some())
        });
    });
}

#[test]
fn faillog_a_slow_removal_is_still_awaited_after_a_read_again() {
    use crate::fail_view::{Change, FailPane, SLOW_AFTER};
    let cfg = tempfile::tempdir().unwrap();
    let gate = Arc::new(std::sync::Mutex::new(()));
    let held = gate.lock().unwrap();
    let hang = {
        let gate = gate.clone();
        move || drop(gate.lock())
    };
    let t0 = Instant::now();
    let mut pane = FailPane::new(Some(cfg.path().to_path_buf()), Default::default());
    let gone = Box::new(entry(1, "복사 실패", "x"));
    assert!(pane.load(Change::Remove(gone), hang, t0));
    assert!(pane.load(Change::None, || {}, t0 + SLOW_AFTER));
    while pane.tick().is_none() {
        std::thread::yield_now();
    }
    assert!(pane.loading(), "the removal is not over");
    drop(held);
    while pane.tick().is_none() {
        std::thread::yield_now();
    }
    assert!(!pane.loading());
}

#[test]
fn faillog_the_mouse_goes_to_a_row_and_two_presses_open_it() {
    let mut e = open(&three(), 100, 24);
    super::mouse::rows_take_the_cursor(&mut e.app, 3);
    let line = e.app.mouse.spots.lines()[1];
    super::mouse::double_click(&mut e.app, line);
    assert!(e.app.faillog.as_ref().unwrap().inside());
}

/// What is typed in the window has the arrows: the mouse sends none.
#[test]
fn faillog_rows_wait_while_something_is_typed() {
    let mut e = open(&three(), 100, 24);
    e.app.mono = fake_mono;
    press(&mut e.app, KeyCode::Char('/'));
    assert!(e.app.pane_typing());
    draw_text(&mut e.app, 100, 24);
    super::job_window::advance(1000);
    let line = e.app.mouse.spots.lines()[1];
    let at = |app: &App| {
        let pane = app.faillog.as_ref().unwrap();
        (pane.current().map(|e| e.summary.clone()), pane.inside())
    };
    let before = at(&e.app);
    for _ in 0..2 {
        super::mouse::click_unseen(&mut e.app, (line.x + 1, line.y));
    }
    assert_eq!(at(&e.app), before);
    assert!(e.app.pane_typing());
}
