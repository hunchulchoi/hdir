//! HDIR-274: keys typed with the Korean input source on.

use super::*;
use crate::docker_run::fake::Fake as FakeDocker;
use crate::i18n::{Lang, with_lang};

fn hit(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn chord(app: &mut App, c: char, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), mods));
}

fn notice(app: &App) -> Option<char> {
    app.hangul_notice.as_ref().map(|n| n.ch)
}

/// The next key comes later than the one before it, as a person's own.
fn slow(app: &mut App) {
    app.palette_paste_gap = Duration::ZERO;
}

fn wait(app: &mut App, what: &str, ok: impl Fn(&App) -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(30);
    while !ok(app) {
        assert!(std::time::Instant::now() < end, "timed out: {what}");
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn docker() -> (TempDir, App) {
    let id = "a".repeat(64);
    let line = format!(
        "{{\"ID\":\"{id}\",\"Names\":\"web\",\"Image\":\"nginx\",\"State\":\"running\",\
\"Status\":\"Up 2 hours\",\"Ports\":\"\",\"CreatedAt\":\"2024-05-01 10:00:00 +0900 KST\"}}\n"
    );
    let (t, mut app, _f) = fixture_trash();
    app.docker_local = Some(FakeDocker::listing(&line));
    app.panel_action(Action::Docker);
    wait(&mut app, "the list", |a| {
        a.docker.as_ref().is_some_and(|p| !p.loading())
    });
    (t, app)
}

fn quit_asked() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.settings.confirm_quit = true;
    press(&mut app, KeyCode::Char('q'));
    assert!(app.quit_asking());
    (t, app)
}

// ---- where the box shows

#[test]
fn hangul_in_the_leader_menu_runs_nothing_and_keeps_the_path() {
    let (_t, mut app) = fixture();
    slow(&mut app);
    let sort = app.panels[0].sort;
    hit(&mut app, "\\ㄴㄴ");
    assert_eq!(notice(&app), Some('ㄴ'));
    assert_eq!(app.panels[0].sort, sort);
    press(&mut app, KeyCode::Esc);
    assert!(notice(&app).is_none());
    assert!(app.leader.is_some(), "the menu is still there");
    hit(&mut app, "sㅡ");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.leader.as_ref().unwrap().1.path, vec!['s']);
}

#[test]
fn hangul_in_the_panel_shows_the_box_and_does_nothing() {
    for c in ['ㅂ', 'ㅇ', '바', 'ㅘ', '\u{1100}'] {
        let (_t, mut app) = fixture();
        app.settings.confirm_quit = false;
        press(&mut app, KeyCode::Char(c));
        assert_eq!(notice(&app), Some(c));
        assert!(app.running && app.dialog.is_none() && app.status.is_none());
        assert_eq!(app.panels[0].cursor, 0);
    }
}

#[test]
fn the_viewer_shows_the_box_and_its_search_box_takes_the_hangul() {
    let (_t, mut app) = fixture();
    slow(&mut app);
    app.view_path(app.panels[0].cwd.join("f.txt"));
    wait(&mut app, "the file", |a| {
        a.viewer.as_ref().is_some_and(|v| v.path.ends_with("f.txt"))
    });
    for _ in 0..50 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    press(&mut app, KeyCode::Char('ㅂ'));
    assert!(app.viewer.is_some(), "not quit");
    assert_eq!(notice(&app), Some('ㅂ'));
    press(&mut app, KeyCode::Char(' '));
    assert!(notice(&app).is_none());
    press(&mut app, KeyCode::Char('/'));
    hit(&mut app, "ㅂ가");
    assert!(notice(&app).is_none(), "text");
    let input = &app.viewer.as_ref().unwrap().input;
    assert_eq!(input.as_deref(), Some("ㅂ가"));
}

#[test]
fn views_with_command_keys_show_the_box() {
    let (_t, mut app) = fixture();
    app.panel_action(Action::JobList);
    press(&mut app, KeyCode::Char('ㅂ'));
    assert!(app.job_list.is_some() && notice(&app).is_some());
}

#[test]
fn a_pane_shows_the_box_for_any_hangul_letter_and_filters_with_it_behind_the_slash() {
    let (_t, mut app) = docker();
    slow(&mut app);
    for c in ['ㄱ', 'ㅂ'] {
        press(&mut app, KeyCode::Char(c));
        assert_eq!(notice(&app), Some(c), "each letter is a key or nothing");
        assert!(!app.docker.as_ref().unwrap().typing());
        press(&mut app, KeyCode::Esc);
        assert!(app.docker.is_some(), "Esc closed the box only");
    }
    hit(&mut app, "/ㅂㄱ가");
    assert!(notice(&app).is_none());
    assert_eq!(app.docker.as_ref().unwrap().filter(), "ㅂㄱ가");
}

/// (the window version composes Hangul there and nowhere else)
#[test]
fn text_is_taken_in_fields_and_filters_and_not_where_letters_are_keys() {
    let (_t, mut app) = quit_asked();
    assert!(!app.takes_text(), "a question");
    press(&mut app, KeyCode::Esc);
    assert!(!app.takes_text(), "the files");
    hit(&mut app, "\\");
    assert!(app.leader.is_some() && !app.takes_text(), "the menu");
    press(&mut app, KeyCode::Esc);
    hit(&mut app, ":");
    assert!(
        app.cmdline.is_some() && app.takes_text(),
        "the command line"
    );
    press(&mut app, KeyCode::Esc);
    assert!(!app.takes_text());
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_some() && app.takes_text(), "a new name");
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::JobList);
    assert!(!app.takes_text(), "the job list");
    let (_t, mut app) = docker();
    assert!(!app.takes_text(), "a pane");
    hit(&mut app, "/");
    assert!(app.takes_text(), "its filter");
}

#[test]
fn a_configured_hangul_binding_wins() {
    let (_t, mut app) = configured("[keys.bind]\nhelp = [\"ㅂ\"]\n", None);
    press(&mut app, KeyCode::Char('ㅂ'));
    assert!(app.screen.is_some() && notice(&app).is_none());
    let (_t, mut app) = configured("[keys.leader]\n\"ㅡ\" = \"help\"\n", None);
    hit(&mut app, "\\ㅡ");
    assert!(app.screen.is_some() && notice(&app).is_none());
    let (_t, mut app) = configured("[keys]\nleader_key = \"ㅂ\"\n", None);
    hit(&mut app, "ㅂ");
    assert!(app.leader.is_some() && notice(&app).is_none());
}

#[test]
fn switched_off_the_key_does_what_it_did() {
    let (_t, mut app) = configured("hangul_notice = false\n", None);
    hit(&mut app, "\\");
    with_lang(Lang::Ko, || hit(&mut app, "ㅡ"));
    assert!(notice(&app).is_none() && app.monitor.is_none());
    assert_eq!(app.status.as_deref(), Some("없는 키"));
}

// ---- closing

#[test]
fn another_hangul_key_changes_the_character_and_a_latin_one_is_handled() {
    let (_t, mut app) = fixture();
    slow(&mut app);
    app.settings.confirm_quit = true;
    hit(&mut app, "ㅇㅂ");
    assert_eq!(notice(&app), Some('ㅂ'));
    press(&mut app, KeyCode::Char('q'));
    assert!(notice(&app).is_none());
    assert!(app.quit_asking(), "no need to press twice");
}

#[test]
fn esc_enter_and_space_only_close() {
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char(' ')] {
        let (_t, mut app) = fixture();
        slow(&mut app);
        app.panels[0].cursor = 1;
        let cwd = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Char('ㅇ'));
        press(&mut app, code);
        assert!(notice(&app).is_none());
        assert_eq!(app.panels[0].cwd, cwd);
        assert!(app.running);
    }
}

#[test]
fn the_keys_that_came_with_the_hangul_one_do_nothing() {
    let (_t, mut app) = fixture();
    app.settings.confirm_quit = false;
    // the Enter or the digit that made the input method commit; a slow
    // machine must not look like a person's pause
    app.palette_paste_gap = Duration::from_secs(3600);
    press(&mut app, KeyCode::Char('ㅇ'));
    press(&mut app, KeyCode::Enter);
    assert!(notice(&app).is_some());
    // a paste
    slow(&mut app);
    app.burst = true;
    hit(&mut app, "q한q");
    app.handle_key(KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
    app.burst = false;
    assert!(app.running);
    assert_eq!(notice(&app), Some('한'));
    app.palette_settle = Duration::ZERO;
    press(&mut app, KeyCode::F(10));
    assert!(!app.running, "a later key is the person's own");
}

#[test]
fn over_a_question_a_key_only_closes_the_box() {
    for code in [
        KeyCode::Char('y'),
        KeyCode::Char('n'),
        KeyCode::F(10),
        KeyCode::Esc,
    ] {
        let (_t, mut app) = quit_asked();
        slow(&mut app);
        press(&mut app, KeyCode::Char('ㅛ'));
        assert_eq!(notice(&app), Some('ㅛ'));
        assert!(app.running && app.quit_asking());
        press(&mut app, code);
        assert!(notice(&app).is_none());
        assert!(app.running && app.quit_asking(), "{code:?}");
    }
}

thread_local! {
    static SKIPPED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The monotonic clock, moved on by [`wait_secs`].
fn later_clock() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now) + Duration::from_secs(SKIPPED.get())
}

fn wait_secs(n: u64) {
    SKIPPED.set(SKIPPED.get() + n);
}

#[test]
fn the_settle_time_of_a_question_starts_again() {
    let (t, mut app) = fixture();
    app.mono = later_clock;
    app.palette_settle = Duration::from_secs(3600);
    app.panels[0].cursor = 3;
    app.panel_action(Action::DeletePermanent);
    press(&mut app, KeyCode::Left);
    wait_secs(5);
    press(&mut app, KeyCode::Char('ㅛ'));
    wait_secs(5);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && app.job.is_none());
    assert!(t.path().join("f.txt").exists());
}

#[test]
fn a_confirm_question_is_not_answered_by_a_second_enter() {
    let (_t, mut app) = quit_asked();
    slow(&mut app);
    press(&mut app, KeyCode::Char('ㅇ'));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert!(app.running && app.quit_asking());
}

#[test]
fn closing_the_window_works_under_the_box() {
    let (_t, mut app) = fixture();
    app.settings.confirm_quit = true;
    press(&mut app, KeyCode::Char('ㅇ'));
    app.request_quit();
    assert!(notice(&app).is_none() && app.quit_asking());
}

// ---- the box

fn drawn(app: &mut App, w: u16, h: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let (mut row, mut x) = (String::new(), 0);
            while x < w {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_box_in_both_languages_at_80x24_and_60x18() {
    for (w, h) in [(80, 24), (60, 18)] {
        for (lang, parts) in [
            (
                Lang::Ko,
                [
                    "한글 입력 상태",
                    "'ㅇ' 키가 눌렸습니다 (영문 자리: d).",
                    "영문 입력으로 바꾼 뒤 다시 누르세요.",
                    "\\ 메뉴의 숫자 키는 한글 상태에서도 됩니다.",
                    "Esc/Enter: 닫기",
                ],
            ),
            (
                Lang::En,
                [
                    "Korean input is on",
                    "Typed 'ㅇ' (the d key).",
                    "Switch to English input and press again.",
                    "Digits in the \\ menu work in Korean too.",
                    "Esc/Enter: close",
                ],
            ),
        ] {
            with_lang(lang, || {
                let (_t, mut app) = fixture();
                press(&mut app, KeyCode::Char('ㅇ'));
                let s = drawn(&mut app, w, h);
                for p in parts {
                    assert!(s.contains(p), "{w}x{h} {p}\n{s}");
                }
            });
        }
    }
}

#[test]
fn the_box_is_centred_whole_and_framed_at_80x24_and_60x18() {
    for (w, h) in [(80u16, 24u16), (60, 18)] {
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                let (_t, mut app) = fixture();
                press(&mut app, KeyCode::Char('ㅇ'));
                let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
                t.draw(|f| app.draw(f)).unwrap();
                let buf = t.backend().buffer().clone();
                let at = |x: u16, y: u16| buf[(x, y)].symbol().to_string();
                let shown = drawn(&mut app, w, h);
                // the box's corners: no other corner is on these rows
                let corner = |y: u16, set: &[&str]| -> Vec<u16> {
                    (0..w)
                        .filter(|&x| set.contains(&at(x, y).as_str()))
                        .collect()
                };
                let top = (0..h)
                    .find(|&y| {
                        corner(y, &["┌", "╭"]).len() == 1 && corner(y, &["┐", "╮"]).len() == 1
                    })
                    .expect(&shown);
                let (l, r) = (corner(top, &["┌", "╭"])[0], corner(top, &["┐", "╮"])[0]);
                let bottom = (top + 1..h)
                    .find(|&y| ["└", "╰"].contains(&at(l, y).as_str()))
                    .expect(&shown);
                assert!(
                    ["┘", "╯"].contains(&at(r, bottom).as_str()),
                    "{w}x{h}\n{shown}"
                );
                for y in top + 1..bottom {
                    assert_eq!(
                        (at(l, y), at(r, y)),
                        ("│".into(), "│".into()),
                        "{w}x{h} row {y}\n{shown}"
                    );
                }
                // the title on the top edge, the hint on the bottom one, three
                // lines inside (the \\ menu works on the panel)
                // (a wide character's second cell is not a character: read the
                // rows as drawn)
                let row = |y: u16| {
                    shown
                        .lines()
                        .nth(y as usize)
                        .unwrap_or_default()
                        .to_string()
                };
                let title = crate::i18n::t("한글 입력 상태", "Korean input is on");
                let hint = crate::i18n::t("Esc/Enter: 닫기", "Esc/Enter: close");
                assert!(row(top).contains(title), "{w}x{h}\n{shown}");
                assert!(row(bottom).contains(hint), "{w}x{h}\n{shown}");
                assert_eq!(bottom - top, 4, "{w}x{h}\n{shown}");
                // centred, give or take one
                assert!(l.abs_diff(w - 1 - r) <= 1, "{w}x{h}: {l} .. {r}");
                assert!(
                    top.abs_diff(h - 1 - bottom) <= 1,
                    "{w}x{h}: {top} .. {bottom}"
                );
            });
        }
    }
}

#[test]
fn the_box_says_nothing_of_digits_without_a_menu_and_no_latin_for_a_syllable() {
    with_lang(Lang::Ko, || {
        let (_t, mut app) = quit_asked();
        press(&mut app, KeyCode::Char('요'));
        let s = drawn(&mut app, 80, 24);
        assert!(s.contains("'요' 키가 눌렸습니다."), "{s}");
        assert!(!s.contains("숫자 키") && !s.contains("영문 자리"), "{s}");
    });
}

// ---- chords

#[test]
fn a_chord_with_a_jamo_is_the_latin_chord() {
    let (_t, mut app) = fixture();
    let mode = app.mode;
    chord(&mut app, 'ㅅ', KeyModifiers::CONTROL);
    assert!(app.mode != mode, "Ctrl+ㅅ = Ctrl+T");
}

#[test]
fn a_configured_hangul_chord_wins() {
    let (_t, mut app) = configured("[keys.bind]\nhelp = [\"Ctrl+ㅅ\"]\n", None);
    let mode = app.mode;
    chord(&mut app, 'ㅅ', KeyModifiers::CONTROL);
    assert!(app.screen.is_some() && app.mode == mode);
}

#[test]
fn a_ctrl_chord_clears_a_text_field_as_the_latin_one_does() {
    let (_t, mut app) = fixture();
    app.panel_action(Action::Mkdir);
    hit(&mut app, "ab");
    chord(&mut app, 'ㅕ', KeyModifiers::CONTROL);
    hit(&mut app, "c");
    assert_eq!(input_value(&app), "c");
}

// ---- text stays as typed

fn input_value(app: &App) -> String {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => value.clone(),
        other => panic!(
            "no text field: {other:?}",
            other = other.as_ref().map(|d| &d.0)
        ),
    }
}

#[test]
fn a_dialog_text_field_keeps_jamo() {
    for action in [Action::Mkdir, Action::FindFiles] {
        let (_t, mut app) = fixture();
        app.panel_action(action);
        press_mod(&mut app, 'u', KeyModifiers::CONTROL);
        hit(&mut app, "ㅇㅛ\\ㅜ");
        assert_eq!(input_value(&app), "ㅇㅛ\\ㅜ", "{action:?}");
    }
}

fn press_mod(app: &mut App, c: char, mods: KeyModifiers) {
    chord(app, c, mods);
}

#[test]
fn the_filter_and_the_command_line_keep_jamo() {
    let (_t, mut app) = fixture();
    app.panel_action(Action::Filter);
    hit(&mut app, "ㅇㅂ");
    assert_eq!(app.filter_input.as_ref().unwrap().value, "ㅇㅂ");
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::CommandLine);
    hit(&mut app, "ㅇㅂ");
    assert_eq!(app.cmdline.as_ref().unwrap().value, "ㅇㅂ");
}

#[test]
fn the_palette_and_the_help_search_keep_jamo() {
    let (_t, mut app) = fixture();
    app.panel_action(Action::CommandPalette);
    hit(&mut app, "ㅇㅂ");
    assert_eq!(app.palette.as_ref().unwrap().query, "ㅇㅂ");
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::Help);
    hit(&mut app, "ㅇㅂ");
    assert_eq!(app.screen.as_ref().unwrap().query, "ㅇㅂ");
}

#[test]
fn rename_and_the_jumps_keep_jamo() {
    for action in [Action::Rename, Action::FileJump, Action::DirJump] {
        let (_t, mut app) = fixture();
        select_down(&mut app);
        app.panel_action(action);
        hit(&mut app, "ㅇ");
        assert_eq!(notice(&app), None, "{action:?}");
        let typed = match action {
            Action::FileJump => app.jump.as_ref().unwrap().query.clone(),
            Action::DirJump => app.dir_jump.as_ref().unwrap().query.clone(),
            _ => input_value(&app),
        };
        assert!(typed.contains('ㅇ'), "{action:?}: {typed}");
    }
}

#[test]
fn the_tree_search_keeps_jamo_and_the_tree_itself_shows_the_box() {
    let (_t, mut app) = fixture();
    slow(&mut app);
    app.panel_action(Action::Tree);
    assert!(app.tree.is_some());
    hit(&mut app, "ㅇ");
    assert_eq!(notice(&app), Some('ㅇ'));
    press(&mut app, KeyCode::Esc);
    assert_eq!(notice(&app), None);
    app.tree.as_mut().unwrap().search_open();
    hit(&mut app, "ㅇ");
    assert_eq!(notice(&app), None);
    assert_eq!(app.tree.as_ref().unwrap().search_query(), "ㅇ");
}

// ---- a job while the box is open

/// A copy of `a.txt` onto one that is there: the job asks.
fn copy_that_asks() -> (TempDir, App) {
    let (tmp, mut app) = fixture_job();
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    select_down(&mut app);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    (tmp, app)
}

#[test]
fn a_job_question_that_comes_under_the_box_is_not_answered_by_closing_it() {
    let (tmp, mut app) = copy_that_asks();
    slow(&mut app);
    // as the program sets it (startup)
    app.ask_guard = Duration::from_millis(400);
    hit(&mut app, "ㅇ");
    assert_eq!(notice(&app), Some('ㅇ'));
    wait(&mut app, "the question", |a| {
        matches!(a.dialog, Some((_, PendingAction::Conflict)))
    });
    assert_eq!(notice(&app), Some('ㅇ'), "the box stays");
    // and does not hide it
    let (question, both) = {
        let kept = app.hangul_notice.take();
        let q = drawn(&mut app, 80, 24);
        app.hangul_notice = kept;
        (q, drawn(&mut app, 80, 24))
    };
    let rows = |s: &str| -> Vec<String> { s.lines().map(str::to_string).collect() };
    let (question, both) = (rows(&question), rows(&both));
    assert!(both[..5].iter().any(|l| l.contains('ㅇ')), "{both:#?}");
    assert_eq!(question[5..], both[5..]);
    // the Enter that closes the box does not answer the question
    press(&mut app, KeyCode::Enter);
    assert_eq!(notice(&app), None);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    // nor does a key that would, right after
    press(&mut app, KeyCode::Char('o'));
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    assert_eq!(
        fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
        "OLD"
    );
}

#[test]
fn a_job_that_ends_under_the_box_leaves_it_open_and_esc_only_closes_it() {
    let (tmp, mut app) = fixture_job();
    slow(&mut app);
    select_down(&mut app);
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    hit(&mut app, "ㅇ");
    assert_eq!(notice(&app), Some('ㅇ'));
    wait_job(&mut app);
    assert_eq!(
        notice(&app),
        Some('ㅇ'),
        "the end of a job does not close it"
    );
    assert!(tmp.path().join("dst/a.txt").exists());
    let cursor = app.panels[0].cursor;
    press(&mut app, KeyCode::Esc);
    assert_eq!(notice(&app), None);
    assert!(app.dialog.is_none() && app.running);
    assert_eq!(app.panels[0].cursor, cursor);
}

#[test]
fn a_key_the_box_takes_is_a_key_between_two_closes() {
    let (_t, mut app) = fixture();
    slow(&mut app);
    app.panels[0].cursor = 3;
    app.panel_action(Action::DeletePermanent);
    app.request_quit();
    assert!(app.running, "a question is open");
    press(&mut app, KeyCode::Char('ㅇ'));
    press(&mut app, KeyCode::Esc);
    app.request_quit();
    assert!(app.running, "not the second close in a row");
    app.request_quit();
    assert!(!app.running);
}
