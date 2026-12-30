//! HDIR-535: what is new, in the window about a new version and after an
//! update. The texts and the file of what was shown are the test's own.

use super::*;
use std::sync::atomic::Ordering::SeqCst;

const SERVER: &str = "## 0.1.3\nko: 셋이 새로움\nen: three is new\n## 0.1.2\nko: 둘이 새로움\nen: two is new\n## 0.1.1\nko: 지금 것\nen: the one that runs\n";
const OWN: &str = "## 0.1.2\nko: 아직 아님\nen: not yet\n## 0.1.1\nko: 하나가 새로움\nen: one is new\n## 0.1.0\nko: 영도 새로움\nen: zero is new\n## 0.0.9\nko: 옛것\nen: old\n";

fn with_changes(body: &str, text: &str) -> Arc<Fake> {
    let server = Fake::answering(body);
    *server.changes.lock().unwrap() = Some(text.into());
    server
}

/// The first start of 0.1.1 after `before` ran here.
fn updated(before: &str, config: &str, change: impl FnOnce(&mut crate::update::Env)) -> T {
    let t = setup_with(PLAIN, Fake::answering("0.1.1"), config, |e| {
        e.own_changes = OWN;
        change(e);
    });
    seen_is(&t, Some(before));
    may_come(t)
}

fn seen_file(t: &T) -> PathBuf {
    t.dir.path().join("상태 'x'").join("seen-version")
}

fn seen_is(t: &T, text: Option<&str>) {
    let file = seen_file(t);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    if let Some(text) = text {
        fs::write(file, format!("{text}\n")).unwrap();
    }
}

fn seen(t: &T) -> Option<String> {
    let text = fs::read_to_string(seen_file(t)).ok()?;
    Some(text.trim_end().to_string())
}

fn settle_news(app: &mut App) {
    let start = Instant::now();
    // (looks, then takes, then shows)
    for _ in 0..3 {
        app.tick();
        while app.news_waits() || app.update_checking() || app.update_claiming() {
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            std::thread::sleep(Duration::from_millis(2));
            app.tick();
        }
    }
}

fn is_news(app: &App) -> bool {
    matches!(app.dialog, Some((_, PendingAction::News(_))))
}

#[test]
fn the_window_about_a_new_version_lists_what_is_new() {
    with_lang(Lang::Ko, || {
        let server = with_changes(&formula("0.1.3"), SERVER);
        let mut t = may_come(setup_with(BREW, server, "", |_| {}));
        settle(&mut t.app);
        let (lines, buttons, chosen) = told(&t.app).expect("the window");
        assert_eq!((buttons.len(), chosen), (3, 1));
        assert!(!lines.join("\n").contains("http"), "{lines:?}");
        let drawn = screen(&mut t.app, 80, 24);
        for part in [
            "새 버전 0.1.3 (지금 0.1.1)",
            "- 셋이 새로움",
            "- 둘이 새로움",
            "brew upgrade hunchulchoi/tap/hdir",
            "[ 업데이트(u) ]",
        ] {
            assert!(drawn.contains(part), "{part}: {drawn}");
        }
        assert!(!drawn.contains("지금 것"), "it has that already: {drawn}");
        assert_eq!(t.server.asked_changes.load(SeqCst), 1);
        pass(700);
        press(&mut t.app, 'u');
        assert!(t.app.has_pending_run());
    });
}

fn long() -> String {
    let lines: String = (1..=40).map(|i| format!("ko: 변경 {i}번\n")).collect();
    format!("## 0.1.3\n{lines}")
}

/// Going through the list is no answer, also when the key is held.
#[test]
fn the_arrows_and_the_wheel_go_through_that_list() {
    with_lang(Lang::Ko, || {
        let server = with_changes(&formula("0.1.3"), &long());
        let mut t = may_come(setup_with(BREW, server, "", |_| {}));
        settle(&mut t.app);
        let drawn = screen(&mut t.app, 80, 24);
        assert!(drawn.contains("변경 1번") && !drawn.contains("변경 40번"));
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            t.app.handle_key(key(KeyCode::Down, kind));
        }
        let drawn = screen(&mut t.app, 80, 24);
        assert!(!drawn.contains("변경 2번"), "{drawn}");
        assert!(drawn.contains("변경 3번"), "{drawn}");
        super::super::mouse::wheel(&mut t.app, 40, 10, true);
        let drawn = screen(&mut t.app, 80, 24);
        assert!(!drawn.contains("변경 5번"), "{drawn}");
        assert!(drawn.contains("변경 6번"), "{drawn}");
        t.app.handle_key(key(KeyCode::End, KeyEventKind::Press));
        let drawn = screen(&mut t.app, 80, 24);
        assert!(drawn.contains("변경 40번"), "{drawn}");
        assert!(told(&t.app).is_some());
        assert_eq!(told(&t.app).unwrap().2, 1, "the button is where it was");
        // the panel behind it did not move
        pass(700);
        press(&mut t.app, 'l');
        assert!(t.app.dialog.is_none());
    });
}

#[test]
fn the_update_action_lists_it_and_enter_is_still_yes() {
    with_lang(Lang::Ko, || {
        for (c, runs) in [('\n', true), ('y', true), ('n', false)] {
            let server = with_changes(&formula("0.1.3"), SERVER);
            let mut t = setup_with(BREW, server, "", |_| {});
            settle(&mut t.app);
            ask(&mut t.app);
            assert!(matches!(t.app.dialog, Some((_, PendingAction::Update(_)))));
            let drawn = screen(&mut t.app, 80, 24);
            for part in ["- 셋이 새로움", "- 둘이 새로움", "brew update"] {
                assert!(drawn.contains(part), "{part}: {drawn}");
            }
            let code = match c {
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            };
            t.app.handle_key(key(code, KeyEventKind::Press));
            assert!(t.app.dialog.is_none(), "{c:?}");
            assert_eq!(t.app.has_pending_run(), runs, "{c:?}");
        }
    });
}

/// The commands are what is agreed to: they must be on the screen, the list
/// need not.
#[test]
fn a_screen_without_the_commands_is_not_answered_with_yes() {
    let server = with_changes(&formula("0.1.3"), &long());
    let mut t = setup_with(BREW, server, "", |_| {});
    settle(&mut t.app);
    ask(&mut t.app);
    for (w, h) in [(80, 6), (24, 8)] {
        screen(&mut t.app, w, h);
        press(&mut t.app, 'y');
        assert!(t.app.dialog.is_some(), "{w}x{h}");
        assert!(t.app.pending_update.is_none(), "{w}x{h}");
    }
    let drawn = screen(&mut t.app, 80, 10);
    assert!(drawn.contains("brew upgrade"), "{drawn}");
    press(&mut t.app, 'y');
    assert!(t.app.pending_update.is_some());
}

/// The palette ran it, and the `y` came with its Enter: pasted, no yes, also
/// where the question lists what is new and is another dialog for that.
#[test]
fn a_letter_pasted_after_the_enter_of_the_palette_is_no_yes() {
    for (server, listed) in [
        (Fake::answering(&formula("0.1.3")), false),
        (with_changes(&formula("0.1.3"), SERVER), true),
    ] {
        let mut t = setup_with(BREW, server, "", |_| {});
        settle(&mut t.app);
        ask(&mut t.app);
        let list = matches!(t.app.dialog, Some((Dialog::Choice { .. }, _)));
        assert_eq!(list, listed);
        screen(&mut t.app, 80, 24);
        t.app.palette_paste_gap = Duration::from_secs(3600);
        t.app.palette_ran_at = Some(Instant::now());
        press(&mut t.app, 'y');
        assert!(t.app.dialog.is_some(), "listed: {listed}");
        assert!(t.app.pending_update.is_none(), "listed: {listed}");
        t.app.palette_paste_gap = Duration::ZERO;
        press(&mut t.app, 'y');
        assert!(t.app.pending_update.is_some(), "listed: {listed}");
    }
}

/// An installation with nothing to run: the page, and what is new.
#[test]
fn an_unknown_installation_is_told_what_is_new_as_well() {
    with_lang(Lang::Ko, || {
        let server = with_changes("0.1.3", SERVER);
        let mut t = setup_with(PLAIN, server, "", |_| {});
        settle(&mut t.app);
        ask(&mut t.app);
        let drawn = screen(&mut t.app, 80, 24);
        for part in ["- 셋이 새로움", crate::update::RELEASES_URL, "[ 닫기(c) ]"] {
            assert!(drawn.contains(part), "{part}: {drawn}");
        }
        press(&mut t.app, 'c');
        assert!(t.app.dialog.is_none() && !t.app.has_pending_run());
    });
}

/// A later check that cannot read them keeps those of the same version.
#[test]
fn changes_that_were_read_once_stay() {
    with_lang(Lang::Ko, || {
        let start = NOW.get();
        let server = with_changes(&formula("0.1.3"), SERVER);
        let mut t = setup_with(BREW, server, "", |_| {});
        settle(&mut t.app);
        *t.server.changes.lock().unwrap() = None;
        NOW.set(start + 7 * 3600);
        settle(&mut t.app);
        assert_eq!(t.server.asked_changes.load(SeqCst), 2);
        ask(&mut t.app);
        let drawn = screen(&mut t.app, 80, 24);
        assert!(drawn.contains("- 셋이 새로움"), "{drawn}");
        NOW.set(start);
    });
}

#[test]
fn the_first_start_after_an_update_shows_what_is_new_once() {
    with_lang(Lang::Ko, || {
        let mut t = updated("0.0.9", "", |_| {});
        settle_news(&mut t.app);
        assert!(is_news(&t.app), "{}", status(&t.app));
        assert_eq!(seen(&t).as_deref(), Some("0.1.1"));
        let drawn = screen(&mut t.app, 80, 24);
        for part in [
            "업데이트함: 0.0.9 → 0.1.1",
            "- 하나가 새로움",
            "- 영도 새로움",
            "[ 확인(o) ]",
        ] {
            assert!(drawn.contains(part), "{part}: {drawn}");
        }
        for part in ["옛것", "아직 아님", "http"] {
            assert!(!drawn.contains(part), "{part}: {drawn}");
        }
        // typed when it came: no answer
        press(&mut t.app, 'o');
        assert!(is_news(&t.app));
        pass(700);
        t.app.handle_key(key(KeyCode::Enter, KeyEventKind::Press));
        assert!(t.app.dialog.is_none());
        settle_news(&mut t.app);
        assert!(t.app.dialog.is_none(), "once");
        // nor at the next start
        let state = t.dir.path().join("상태 'x'").join("update-check");
        let mut next = may_come(setup_with(PLAIN, Fake::answering("0.1.1"), "", |e| {
            e.own_changes = OWN;
            e.state = Some(state);
        }));
        settle_news(&mut next.app);
        assert!(next.app.dialog.is_none());
    });
}

/// 0.1.60 and older wrote nothing down: only this version's.
#[test]
fn after_an_hdir_that_wrote_nothing_down_this_version_is_shown() {
    with_lang(Lang::Ko, || {
        let mut t = updated("?", "", |_| {});
        settle_news(&mut t.app);
        let drawn = screen(&mut t.app, 80, 24);
        assert!(drawn.contains("업데이트함: 0.1.1"), "{drawn}");
        assert!(drawn.contains("- 하나가 새로움"), "{drawn}");
        assert!(!drawn.contains("영도 새로움"), "{drawn}");
    });
}

#[test]
fn a_first_start_ever_and_a_same_version_show_nothing() {
    for before in [None, Some("0.1.1"), Some("0.2.0")] {
        let t = setup_with(PLAIN, Fake::answering("0.1.1"), "", |e| {
            e.own_changes = OWN;
        });
        seen_is(&t, before);
        let mut t = may_come(t);
        settle_news(&mut t.app);
        assert!(t.app.dialog.is_none(), "{before:?}");
        let want = before.unwrap_or("0.1.1");
        assert_eq!(seen(&t).as_deref(), Some(want), "{before:?}");
    }
}

/// It waits as the window about a new version does, and is not lost.
#[test]
fn it_waits_until_nothing_is_in_the_way() {
    let mut t = updated("0.1.0", "", |_| {});
    // something is being typed
    t.app.last_input = Some(mono());
    settle_news(&mut t.app);
    assert!(t.app.dialog.is_none());
    assert_eq!(seen(&t).as_deref(), Some("0.1.0"), "not taken yet");
    // another window is open
    pass(5_000);
    let open = Dialog::confirm("other", Vec::new());
    t.app.dialog = Some((open, PendingAction::Notice));
    settle_news(&mut t.app);
    assert!(!is_news(&t.app));
    assert_eq!(seen(&t).as_deref(), Some("0.1.0"));
    t.app.dialog = None;
    settle_news(&mut t.app);
    assert!(is_news(&t.app));
}

/// Taken, and then something came in between: it is still this one's.
#[test]
fn a_window_that_was_kept_away_at_the_last_moment_comes_later() {
    let mut t = updated("0.1.0", "", |_| {});
    let start = Instant::now();
    while seen(&t).as_deref() != Some("0.1.1") {
        assert!(start.elapsed() < Duration::from_secs(30), "not taken");
        assert!(t.app.dialog.is_none());
        t.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    if t.app.dialog.is_none() {
        let open = Dialog::confirm("other", Vec::new());
        t.app.dialog = Some((open, PendingAction::Notice));
        settle_news(&mut t.app);
        t.app.dialog = None;
        settle_news(&mut t.app);
    }
    assert!(is_news(&t.app));
}

/// It asks no server: also with the check off, and in the offline mode.
#[test]
fn it_needs_no_internet() {
    for config in ["[update]\ncheck = false\n", "offline_mode = true\n"] {
        let mut t = updated("0.1.0", config, |_| {});
        settle_news(&mut t.app);
        assert!(is_news(&t.app), "{config}");
        assert_eq!(t.server.curls(), 0);
        assert_eq!(t.server.asked_changes.load(SeqCst), 0);
    }
}

#[test]
fn with_the_notice_on_the_status_line_it_is_told_there() {
    with_lang(Lang::Ko, || {
        let mut t = updated("0.1.0", "[update]\nnotify = \"status\"\n", |_| {});
        t.app.status = Some("다른 말".into());
        settle_news(&mut t.app);
        assert_eq!(status(&t.app), "다른 말");
        t.app.status = None;
        settle_news(&mut t.app);
        assert!(t.app.dialog.is_none());
        let said = status(&t.app);
        assert!(said.contains("업데이트함: 0.1.0 → 0.1.1 ·"), "{said}");
        assert!(said.contains("\\ U"), "{said}");
        assert_eq!(seen(&t).as_deref(), Some("0.1.1"));
        t.app.status = None;
        settle_news(&mut t.app);
        assert_eq!(t.app.status, None, "once");
    });
}

/// `HDIR_NO_UPDATE_CHECK`, and a build that a developer runs.
#[test]
fn some_starts_neither_show_nor_write_it() {
    let off = updated("0.1.0", "", |e| e.off = true);
    let dev = updated("0.1.0", "", |e| {
        e.exe = Some(PathBuf::from("/home/me/hdir/target/debug/hdir"));
    });
    for mut t in [off, dev] {
        settle_news(&mut t.app);
        assert!(t.app.dialog.is_none());
        assert_eq!(seen(&t).as_deref(), Some("0.1.0"));
    }
}

/// The way to it later on: `\ U` when there is no newer version.
#[test]
fn the_update_action_shows_what_is_new_in_the_running_version() {
    with_lang(Lang::Ko, || {
        let mut t = setup_with(PLAIN, Fake::answering("0.1.1"), "", |e| {
            e.own_changes = OWN;
        });
        settle(&mut t.app);
        ask(&mut t.app);
        let drawn = screen(&mut t.app, 80, 24);
        for part in ["hdir 0.1.1: 최신 버전", "- 하나가 새로움", "[ 닫기(c) ]"] {
            assert!(drawn.contains(part), "{part}: {drawn}");
        }
        assert!(!drawn.contains("영도 새로움"), "{drawn}");
        t.app.handle_key(key(KeyCode::Enter, KeyEventKind::Press));
        assert!(t.app.dialog.is_none());
        // typed on while it was checked: no window over that
        press(&mut t.app, '\\');
        press(&mut t.app, 'U');
        t.app.handle_key(key(KeyCode::Down, KeyEventKind::Press));
        settle(&mut t.app);
        assert!(t.app.dialog.is_none());
        assert!(status(&t.app).contains("최신"), "{}", status(&t.app));
    });
}
