//! The Git pane in the app (HDIR-329). A test build starts no git: these
//! tests bring a reader without the user's settings, and repositories in
//! temporary folders.

use super::*;
use crate::git_run::testrepo::{commit_all, reader, repo, write};
use crate::gitstat::testgit::git;
use crate::testutil::{FakeCmd, ok, session};

pub(super) fn later(app: &mut App) {
    // (hours after what the real clock showed until now: on a slow computer
    // that is some seconds, and the two must not come close)
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    MS.with(|m| m.set(m.get() + 1000));
}

pub(super) fn wait_for(app: &mut App, what: &str, ok: impl Fn(&mut App) -> bool) {
    let start = Instant::now();
    while !ok(app) {
        if start.elapsed() >= Duration::from_secs(60) {
            panic!("no {what}:\n{}", screen(app, 80, 24));
        }
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub(super) fn screen(app: &mut App, w: u16, h: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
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

/// `text` is on the screen, which is printed when it is not.
#[track_caller]
pub(super) fn shows(app: &mut App, w: u16, h: u16, text: &str) {
    let shown = screen(app, w, h);
    assert!(shown.contains(text), "no {text:?} in\n{shown}");
}

pub(super) fn loaded(app: &mut App) {
    wait_for(app, "the repository", |a| {
        a.git.as_ref().is_some_and(|p| !p.loading())
    });
}

/// `e`, and what the worker finds out about the file.
pub(super) fn press_e(app: &mut App) {
    press(app, KeyCode::Char('e'));
    loaded(app);
}

/// An app with the panels at `dir`, able to read repositories.
pub(super) fn app_at(dir: &std::path::Path) -> App {
    let mut app = App::new(dir.to_path_buf(), dir.to_path_buf());
    app.git_reader = Some(Arc::new(reader()));
    app
}

/// A repository with a file of every kind but a conflict: `src/a.rs` staged
/// and changed again, `gone.txt` deleted, `한글 이름.txt` and `notes/` new.
pub(super) fn changed() -> Option<TempDir> {
    let tmp = repo()?;
    let d = tmp.path();
    write(d, "src/a.rs", "one\n");
    write(d, "gone.txt", "was\n");
    commit_all(d, "1");
    write(d, "src/a.rs", "two\n");
    git(d, &["add", "-A"]);
    let mut long = String::from("three\n");
    for i in 0..60 {
        long += &format!("line {i}\n");
    }
    write(d, "src/a.rs", &long);
    std::fs::remove_file(d.join("gone.txt")).unwrap();
    write(d, "한글 이름.txt", "new\n");
    write(d, "notes/x", "1\n");
    Some(tmp)
}

/// The app with the pane open and read.
pub(super) fn open(dir: &std::path::Path) -> App {
    let mut app = app_at(dir);
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    app
}

/// Put the cursor on the line of the pane that shows `text` below `head`.
pub(super) fn stand_on(app: &mut App, detail: &str) {
    press(app, KeyCode::Home);
    for _ in 0..20 {
        if screen(app, 120, 24).contains(detail) {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("{detail}\n{}", screen(app, 120, 24));
}

#[test]
fn a_test_build_starts_no_git_unless_a_test_brings_one() {
    let (_t, mut app, _f) = fixture_trash();
    app.panel_action(Action::Git);
    loaded(&mut app);
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("git이 PATH에 없습니다"), "{shown}");
}

#[test]
fn the_brackets_go_round_the_lists() {
    let (_t, mut app, _f) = fixture_trash();
    screen(&mut app, 120, 20);
    app.panel_action(Action::Git);
    let at = |app: &App| app.git.as_ref().unwrap().tab_index();
    let first = at(&app);
    let mut seen = vec![first];
    for _ in 0..3 {
        press(&mut app, KeyCode::Char(']'));
        seen.push(at(&app));
    }
    assert_eq!(seen, [0, 1, 2, 3]);
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(at(&app), 0);
    press(&mut app, KeyCode::Char('['));
    assert_eq!(at(&app), 3);
}

#[test]
fn the_leader_x_g_opens_it_and_other_panes_take_its_place() {
    let (_t, mut app, _f) = fixture_trash();
    screen(&mut app, 120, 20);
    type_str(&mut app, "\\xg");
    assert!(app.git.is_some(), "leader x g");
    press(&mut app, KeyCode::Char('q'));
    assert!(app.git.is_none() && app.dialog.is_none());
    for other in [Action::Services, Action::Cron, Action::Docker] {
        app.panel_action(Action::Git);
        assert!(app.git.is_some(), "{other:?}");
        app.panel_action(other);
        assert!(app.git.is_none(), "{other:?}");
    }
    app.panel_action(Action::Git);
    assert!(app.cron.is_none() && app.docker.is_none() && app.services.is_none());
    app.panel_action(Action::Git);
    assert!(app.git.is_none());
    assert_eq!(Action::from_name("git"), Some(Action::Git));
    assert!(matches!(
        crate::palette::offer(Action::Git),
        crate::palette::Offer::Yes
    ));
}

#[test]
fn a_server_panel_only_gets_a_word() {
    let (_t, mut app, _f) = fixture_trash();
    let cmd = FakeCmd::new(|_| ok(""));
    app.panels[0].location = Location::Remote(session(cmd));
    app.panel_action(Action::Git);
    assert!(app.git.is_none());
    assert!(app.status.as_ref().unwrap().contains("이 컴퓨터"));
}

#[test]
fn the_changes_show_at_every_width() {
    let Some(tmp) = changed() else { return };
    let mut app = open(&tmp.path().join("src"));
    for width in [40, 60, 79, 80, 120] {
        let shown = screen(&mut app, width, 24);
        for want in [
            "Git · ",
            "stage됨 (1)",
            "바뀜 (2)",
            "추적 안 함 (2)",
            "M  src/a.rs",
            "D  gone.txt",
            "?  한글 이름.txt",
            "?  notes/",
        ] {
            assert!(shown.contains(want), "{width}: {want}\n{shown}");
        }
        assert_eq!(app.tool_full(), width < 80, "{width}");
    }
    let shown = screen(&mut app, 200, 24);
    assert!(shown.contains("main") && shown.contains("Enter 차이 보기"));
    // the cursor starts on a file, and its line says what it is
    assert!(shown.contains("stage됨 (그 뒤 또 바뀜)"), "{shown}");
    stand_on(&mut app, "바뀜 (stage한 뒤 또 바뀜)");
}

#[test]
fn a_small_window_does_not_break_it() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    for (w, h) in [(1, 1), (3, 3), (10, 4), (20, 6), (200, 5)] {
        screen(&mut app, w, h);
    }
}

#[test]
fn nothing_else_in_the_pane_changes_the_repository() {
    let Some(tmp) = changed() else { return };
    let state = || {
        let out = std::process::Command::new("git")
            .envs(crate::gitstat::testgit::alone())
            .arg("-C")
            .arg(tmp.path())
            .args(["status", "--porcelain=v2", "-z", "--branch"])
            .output()
            .unwrap();
        out.stdout
    };
    let before = state();
    let mut app = open(tmp.path());
    let hint = screen(&mut app, 200, 24);
    assert!(
        hint.contains("c 커밋") && hint.contains("t stage"),
        "{hint}"
    );
    for list in ['g', 'h', 'b', 's'] {
        press(&mut app, KeyCode::Char(list));
        loaded(&mut app);
        // (in the changes `t` and `a` do: here no git writes; `d` asks there)
        // (`c` opens a form in the changes, `a` a question in the branches and
        // the stashes)
        let keys = match list {
            'g' => "tawm ",
            'b' | 's' => "tcdum ",
            _ => "tcadwm ",
        };
        for c in keys.chars() {
            press(&mut app, KeyCode::Char(c));
            assert!(app.dialog.is_none() && app.compare.is_none(), "{list}{c}");
            assert!(app.git.is_some(), "{list}{c}");
        }
        for n in [2, 6, 7, 8] {
            if n == 7 && matches!(list, 'b' | 's') || n == 8 && list == 'g' {
                continue;
            }
            press(&mut app, KeyCode::F(n));
            assert!(app.dialog.is_none(), "{list} F{n}");
        }
        // and what is in the line
        for _ in 0..2 {
            press(&mut app, KeyCode::Enter);
            loaded(&mut app);
            if app.compare.is_some() {
                wait_for(&mut app, "the diff", |a| {
                    a.compare.as_ref().is_some_and(|c| !c.running())
                });
                press(&mut app, KeyCode::Esc);
            }
        }
    }
    assert_eq!(state(), before);
}

#[test]
fn enter_shows_the_diff_over_the_pane_and_escape_comes_back() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    stand_on(&mut app, "바뀜 (stage한 뒤 또 바뀜)");
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the diff", |a| {
        a.compare.as_ref().is_some_and(|c| !c.running())
    });
    let shown = screen(&mut app, 120, 24);
    for want in ["src/a.rs (stage)", "src/a.rs (작업 폴더)", "two", "three"] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    // the keys are the diff's, not the list's under it
    press(&mut app, KeyCode::Down);
    assert_eq!(app.compare.as_ref().unwrap().scroll, 1);
    press(&mut app, KeyCode::Esc);
    assert!(app.compare.is_none() && app.git.is_some());
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("바뀜 (stage한 뒤 또 바뀜)"), "{shown}");

    // an untracked folder has none
    stand_on(&mut app, "notes · 추적 안 함");
    press(&mut app, KeyCode::Enter);
    assert!(app.compare.is_none());
    assert!(app.status.as_ref().unwrap().contains("o로"));
}

#[test]
fn o_goes_to_the_file_in_the_panel() {
    let Some(tmp) = changed() else { return };
    for width in [120, 60] {
        let mut app = open(tmp.path());
        stand_on(&mut app, "바뀜 (stage한 뒤 또 바뀜)");
        screen(&mut app, width, 24);
        press(&mut app, KeyCode::Char('o'));
        wait_for(&mut app, "the folder", |a| {
            a.panels[0].cwd.ends_with("src") && name_at(a, 0) == "a.rs"
        });
        // the panel can be seen and has the keys
        screen(&mut app, width, 24);
        assert!(!app.git_takes_keys(), "{width}");
        // it goes where it covered the panel
        assert_eq!(app.git.is_some(), width == 120, "{width}");
    }
}

#[test]
fn e_edits_the_file_and_the_list_is_read_again() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    app.editor_vars = (None, Some("vim".into()));
    let top = tmp.path().to_path_buf();
    app.editor_runner = Arc::new(move |_| {
        write(&top, "made-by-the-editor", "1\n");
        Ok(())
    });
    stand_on(&mut app, "gone.txt · 바뀜");
    press_e(&mut app);
    assert!(!app.has_pending_edit(), "a deleted file");
    assert!(app.status.as_ref().unwrap().contains("지워진"));
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    press_e(&mut app);
    assert!(app.has_pending_edit());
    app.run_edit(|f| Ok(f()));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("made-by-the-editor"), "{shown}");
    // the cursor is still on the file
    assert!(shown.contains("한글 이름.txt · 추적 안 함"), "{shown}");
}

#[test]
fn the_slash_filters_what_was_read() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    press(&mut app, KeyCode::Char('/'));
    // letters that are commands, and the leader key, are text now
    type_str(&mut app, "x\\");
    assert!(app.git.is_some() && app.leader.is_none());
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("/x\\_") && shown.contains("맞는 것 없음"));
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    type_str(&mut app, "한글");
    assert!(app.hangul_notice.is_none(), "it is text here");
    press(&mut app, KeyCode::Enter);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("?  한글 이름.txt"), "{shown}");
    assert!(!shown.contains("gone.txt · ") && !shown.contains("D  gone.txt"));
    // Esc: first the filter, then the window
    press(&mut app, KeyCode::Esc);
    assert!(screen(&mut app, 120, 24).contains("D  gone.txt"));
    press(&mut app, KeyCode::Esc);
    assert!(app.git.is_none());
}

#[test]
fn a_command_letter_typed_in_korean_only_gets_the_box() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    // ㅌ is on the x key: it does not close the pane
    press(&mut app, KeyCode::Char('ㅌ'));
    assert!(app.hangul_notice.is_some() && app.git.is_some());
    later(&mut app);
    press(&mut app, KeyCode::Esc);
    assert!(app.hangul_notice.is_none() && app.git.is_some());
    // the ₩ of that keyboard opens the menu, whose digits work
    press(&mut app, KeyCode::Char('₩'));
    let menu = screen(&mut app, 120, 24);
    assert!(menu.contains("패널에서 보기"), "{menu}");
    press(&mut app, KeyCode::Char('0'));
    assert!(app.git.is_none());
}

#[test]
fn every_function_is_in_the_menu_too() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    // the size is `f` alone, not an entry of the menu
    let full = app.tool_full();
    type_str(&mut app, "\\f");
    type_str(&mut app, "\\3");
    assert_eq!(app.tool_full(), full);
    type_str(&mut app, "\\/");
    assert!(app.git_typing());
    press(&mut app, KeyCode::Esc);
    type_str(&mut app, "\\r");
    assert!(app.git.as_ref().unwrap().loading());
    loaded(&mut app);
    stand_on(&mut app, "바뀜 (stage한 뒤 또 바뀜)");
    type_str(&mut app, "\\o");
    wait_for(&mut app, "the folder", |a| a.panels[0].cwd.ends_with("src"));
}

/// A repository with a setting hdir does not know.
pub(super) fn odd() -> Option<TempDir> {
    let tmp = changed()?;
    git(tmp.path(), &["config", "strange.key", "SECRET"]);
    Some(tmp)
}

#[test]
fn unknown_settings_are_asked_about_once() {
    let Some(tmp) = odd() else { return };
    let conf = tempfile::tempdir().unwrap();
    let mut app = open(tmp.path());
    app.git = None;
    app.config_dir = Some(conf.path().to_path_buf());
    app.panel_action(Action::Git);
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("strange.key") && !shown.contains("SECRET"));
    assert!(shown.contains("믿고 열기") && !shown.contains("gone.txt · "));

    // a bare Enter in the question cancels
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
    shows(&mut app, 120, 24, "strange.key");
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert!(!app.git.as_ref().unwrap().loading());
    assert!(!crate::git_trust::file(conf.path(), crate::git_trust::Kind::Look).exists());

    let yes = |app: &mut App| {
        press(app, KeyCode::Enter);
        later(app);
        press(app, KeyCode::Left);
        later(app);
        press(app, KeyCode::Enter);
        loaded(app);
    };
    yes(&mut app);
    shows(&mut app, 120, 24, "D  gone.txt");
    let kept = std::fs::read_to_string(crate::git_trust::file(
        conf.path(),
        crate::git_trust::Kind::Look,
    ))
    .unwrap();
    assert!(!kept.contains("SECRET"), "{kept}");

    // another day: it just opens
    app.git = None;
    app.panel_action(Action::Git);
    loaded(&mut app);
    shows(&mut app, 120, 24, "D  gone.txt");

    // another value: the old list stays, but nothing opens before a yes
    git(tmp.path(), &["config", "strange.key", "other"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("strange.key") && shown.contains("D  gone.txt"));
    press(&mut app, KeyCode::Enter);
    assert!(app.compare.is_none() && app.dialog.is_some());
}

/// What is inside the box whose title starts with `title`, without spaces.
fn inside(shown: &str, title: &str) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let mut lines = shown.lines().skip_while(|l| !l.contains(title));
    let head = lines.next().unwrap_or_else(|| panic!("{title}\n{shown}"));
    let at = head.find(title).unwrap();
    let left = head[..at].width();
    let right = left + head[at..at + head[at..].find('┐').unwrap()].width();
    let mut text = String::new();
    for line in lines {
        let mut x = 0;
        for c in line.chars() {
            if x == left && c == '└' {
                return text;
            }
            if x > left && x < right && c != ' ' {
                text.push(c);
            }
            x += c.width().unwrap_or(0);
        }
    }
    panic!("the box has no end\n{shown}");
}

/// Whoever made the repository chose the names: long ones do not push the
/// warning out of the box.
#[test]
fn the_question_is_read_whole_at_every_size() {
    let Some(tmp) = odd() else { return };
    let warning = [
        "저장소를만든사람을믿을때만여세요.",
        "모르는키가하는일은알수없습니다.",
        "이설정이바뀌면다시묻습니다.",
        "[취소]",
    ];
    let ask = |width, height| {
        let mut app = app_at(tmp.path());
        screen(&mut app, width, height);
        app.panel_action(Action::Git);
        loaded(&mut app);
        let shown = screen(&mut app, width, height);
        assert!(shown.contains("Enter 믿고 열기") && !shown.contains("Enter 차이 보기"));
        press(&mut app, KeyCode::Enter);
        let shown = screen(&mut app, width, height);
        (inside(&shown, "┌ 모르는 설정이"), shown)
    };
    let sizes = [(40, 24), (60, 24), (80, 24), (120, 24), (80, 40)];
    for (width, height) in sizes {
        let (text, shown) = ask(width, height);
        for want in warning.iter().chain(&["1개", "strange.key"]) {
            assert!(text.contains(want), "{width}: {want}\n{shown}");
        }
        assert!(!text.contains('…'), "{width}\n{shown}");
    }
    for i in 0..7 {
        let long = format!("odd{i}.{}.end", "long-name-".repeat(18));
        git(tmp.path(), &["config", &long, "1"]);
    }
    for (width, height) in sizes {
        let (text, shown) = ask(width, height);
        for want in warning
            .iter()
            .chain(&["8개", "strange.key", "odd0.", ".end", "외"])
        {
            assert!(text.contains(want), "{width}: {want}\n{shown}");
        }
    }
}

#[test]
fn every_unknown_key_can_be_read_in_the_pane() {
    let Some(tmp) = odd() else { return };
    for i in 0..40 {
        git(tmp.path(), &["config", &format!("odd{i:02}.key"), "1"]);
    }
    let mut app = app_at(tmp.path());
    screen(&mut app, 60, 14);
    app.panel_action(Action::Git);
    loaded(&mut app);
    let shown = screen(&mut app, 60, 14);
    assert!(
        !shown.contains("odd39.key") && shown.contains("↑↓"),
        "{shown}"
    );
    press(&mut app, KeyCode::End);
    let shown = screen(&mut app, 60, 14);
    assert!(shown.contains("odd39.key"), "{shown}");
    press(&mut app, KeyCode::Home);
    let shown = screen(&mut app, 60, 14);
    assert!(shown.contains("저장소 설정에 모르는"), "{shown}");
    // the question says where the rest is
    press(&mut app, KeyCode::Enter);
    let shown = screen(&mut app, 80, 24);
    assert!(
        shown.contains("외 ") && shown.contains("창에서 ↑↓"),
        "{shown}"
    );
}

#[test]
fn a_very_low_window_keeps_the_reason_and_a_file() {
    let Some(tmp) = odd() else { return };
    git(tmp.path(), &["config", "--unset", "strange.key"]);
    let mut app = open(tmp.path());
    git(tmp.path(), &["config", "strange.key", "1"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    // of two lines, one is the keys: the other says why
    shows(&mut app, 60, 4, "저장소 설정에");
    for height in [5, 6, 8] {
        let shown = screen(&mut app, 60, height);
        for want in ["저장소 설정에", "M  src/a.rs"] {
            assert!(shown.contains(want), "{height}: {want}\n{shown}");
        }
    }
}

/// Full screen covers the status bar, so what it says is in the pane; the
/// way out is there all the same.
#[test]
fn a_long_status_leaves_the_way_out_in_the_hint() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    for width in [40, 60, 79] {
        app.status = Some("아주 긴 상태 글 ".repeat(12));
        let shown = screen(&mut app, width, 20);
        assert!(shown.contains("Esc 닫기"), "{width}\n{shown}");
        assert!(shown.contains("아주 긴 상태"), "{width}\n{shown}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_that_leaves_the_repository_is_asked_about_before_it_is_edited() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    let away = tempfile::tempdir().unwrap();
    write(away.path(), "secret", "1\n");
    let link = |to: &std::path::Path, name: &str| {
        std::os::unix::fs::symlink(to, d.join(name)).unwrap();
    };
    link(&away.path().join("secret"), "z-away");
    link(&d.join(".git/config"), "z-config");
    link(std::path::Path::new("../no/such"), "z-dangling");
    link(std::path::Path::new("src/a.rs"), "z-inside");
    let mut app = open(d);
    app.editor_vars = (None, Some("vim".into()));
    for (name, want) in [
        ("z-away", "secret"),
        ("z-config", ".git/config"),
        ("z-dangling", "../no/such"),
    ] {
        stand_on(&mut app, &format!("{name} · 추적 안 함"));
        press_e(&mut app);
        assert!(!app.has_pending_edit(), "{name}");
        let shown = screen(&mut app, 120, 24);
        assert!(shown.contains(want), "{want}\n{shown}");
        // a bare Enter opens nothing
        later(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none() && !app.has_pending_edit(), "{name}");
    }
    stand_on(&mut app, "z-inside · 추적 안 함");
    press_e(&mut app);
    assert!(app.dialog.is_none() && app.has_pending_edit());
    app.pending_edit = None;
    stand_on(&mut app, "z-away · 추적 안 함");
    press_e(&mut app);
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.has_pending_edit());
}

/// It is the same repository when only git's folder moved.
#[test]
fn a_moved_git_folder_is_no_other_repository() {
    let Some(tmp) = changed() else { return };
    let away = tempfile::tempdir().unwrap();
    let mut app = open(tmp.path());
    let to = away.path().join("moved");
    git(
        tmp.path(),
        &["init", "-q", "--separate-git-dir", to.to_str().unwrap()],
    );
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(!shown.contains("없어졌") && shown.contains("D  gone.txt"));
}

/// The list is longer than the pane: what it lacks is said where it is seen.
#[test]
fn a_list_that_is_not_whole_says_so_at_the_top_and_in_the_title() {
    let Some(tmp) = changed() else { return };
    for i in 0..40 {
        write(tmp.path(), &format!("new-{i:02}"), "1\n");
    }
    let mut app = open(tmp.path());
    app.git.as_mut().unwrap().partial_for_test(3);
    for key in [KeyCode::Home, KeyCode::End] {
        press(&mut app, key);
        let shown = screen(&mut app, 120, 24);
        for want in ["45+", "더 있음", "내려받지 않은 파일 3개"] {
            assert!(shown.contains(want), "{key:?}: {want}\n{shown}");
        }
    }
    // and on a low screen the file that the keys are about is still seen
    screen(&mut app, 40, 7);
    press(&mut app, KeyCode::Home);
    shows(&mut app, 40, 7, "stage됨 1개 모두");
    for (key, want) in [(KeyCode::Down, "src/a.rs"), (KeyCode::End, "한글 이름.txt")] {
        press(&mut app, key);
        let shown = screen(&mut app, 40, 7);
        assert!(shown.contains(&format!("  {want}")), "{shown}");
    }
}

/// The folder it was opened on may go, and a repository inside another one
/// may lose its `.git`: the pane is about the same repository.
#[test]
fn the_pane_stays_with_its_repository() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    let mut app = open(&d.join("src"));
    std::fs::remove_dir_all(d.join("src")).unwrap();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("D  src/a.rs"), "{shown}");

    let inner = d.join("notes");
    git(&inner, &["init", "-q"]);
    let mut app = open(&inner);
    shows(&mut app, 120, 24, "?  x");
    std::fs::rename(inner.join(".git"), inner.join("moved")).unwrap();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("?  x") && !shown.contains("gone.txt"));
    assert!(shown.contains("저장소가 없어졌습니다"), "{shown}");
    assert!(!shown.contains("git 오류"), "{shown}");
    // what is around it is not asked about under its name
    git(d, &["config", "strange.key", "1"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("저장소가 없어졌습니다"), "{shown}");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());

    // the one around it is named by its folder, also as a linked work tree
    let tree = d.join("tree");
    git(d, &["worktree", "add", "-q", tree.to_str().unwrap()]);
    let inner = tree.join("inner");
    write(&inner, "x", "1\n");
    git(&inner, &["init", "-q"]);
    git(d, &["config", "--unset", "strange.key"]);
    let mut app = open(&inner);
    std::fs::rename(inner.join(".git"), inner.join("moved")).unwrap();
    git(d, &["config", "strange.key", "1"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 200, 24);
    assert!(
        shown.contains("없어졌") && !shown.contains("worktrees"),
        "{shown}"
    );
}

#[test]
fn the_cursor_follows_a_file_that_was_staged_elsewhere() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    git(tmp.path(), &["add", "한글 이름.txt"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("한글 이름.txt · stage됨"), "{shown}");
}

#[test]
fn a_staged_file_that_is_gone_is_not_edited() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    write(d, "short-lived", "1\n");
    git(d, &["add", "short-lived"]);
    std::fs::remove_file(d.join("short-lived")).unwrap();
    let mut app = open(d);
    app.editor_vars = (None, Some("vim".into()));
    stand_on(&mut app, "short-lived · stage됨");
    press_e(&mut app);
    assert!(!app.has_pending_edit());
    assert!(app.status.as_ref().unwrap().contains("지워진"));
}

#[test]
fn editing_a_file_elsewhere_leaves_the_cursor_of_the_panel() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    write(d, "tests/a.rs", "1\n");
    write(d, "tests/z.rs", "1\n");
    let mut app = open(&d.join("tests"));
    app.editor_vars = (None, Some("vim".into()));
    app.editor_runner = Arc::new(|_| Ok(()));
    let place = |app: &App| {
        let p = &app.panels[0];
        p.entries[p.cursor].name.clone()
    };
    app.panels[0].cursor = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "z.rs")
        .unwrap();
    stand_on(&mut app, "src/a.rs · 바뀜");
    press_e(&mut app);
    app.run_edit(|f| Ok(f()));
    settle(&mut app);
    loaded(&mut app);
    assert_eq!(place(&app), "z.rs");
}

#[test]
fn a_yes_that_cannot_be_kept_opens_this_once() {
    let Some(tmp) = odd() else { return };
    let conf = tempfile::tempdir().unwrap();
    std::fs::write(
        crate::git_trust::file(conf.path(), crate::git_trust::Kind::Look),
        "not [ toml",
    )
    .unwrap();
    let mut app = app_at(tmp.path());
    app.config_dir = Some(conf.path().to_path_buf());
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    press(&mut app, KeyCode::Enter);
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    loaded(&mut app);
    // why, and which file: it stays on the screen, whole
    for width in [60, 120] {
        let shown = screen(&mut app, width, 40);
        let squashed: String = shown
            .lines()
            .flat_map(|l| l.rsplit('│').nth(1).unwrap_or_default().chars())
            .filter(|c| *c != ' ')
            .collect();
        for want in ["이번에만", "git-trust.toml", "읽기실패"] {
            assert!(squashed.contains(want), "{width}: {want}\n{shown}");
        }
        assert!(shown.contains("D  gone.txt"), "{shown}");
    }
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    assert!(
        screen(&mut app, 200, 24).contains("Enter 차이 보기"),
        "still open"
    );
    assert_eq!(app.git.as_ref().unwrap().rows_for_test(), 5);
}

/// A program the repository names after it was opened does not run either.
#[test]
fn settings_that_come_later_are_asked_about_before_anything_is_read() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    let mut app = open(d);
    stand_on(&mut app, "바뀜 (stage한 뒤 또 바뀜)");
    let ran = d.join(".git/ran");
    let clean = format!("touch '{}'; cat", ran.display()).replace('\\', "/");
    git(d, &["config", "filter.late.clean", &clean]);
    write(d, ".git/info/attributes", "* filter=late\n");
    // a diff says that it has to be read again
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the diff", |a| {
        a.compare.as_ref().is_some_and(|c| !c.running())
    });
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("filter.late.clean") && !shown.contains("three"));
    assert!(shown.contains("r: 다시 읽고 묻기"), "{shown}");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    shows(&mut app, 120, 24, "filter.late.clean");
    press(&mut app, KeyCode::Enter);
    later(&mut app);
    press(&mut app, KeyCode::Left);
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    loaded(&mut app);
    // same size, other content: git has to look into the file
    write(d, "gone.txt", "saw\n");
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    shows(&mut app, 120, 24, "M  gone.txt");
    assert!(!ran.exists());
    // the program does run when git is asked the plain way
    git(d, &["status"]);
    assert!(ran.exists(), "the filter of this test");
}

#[test]
fn a_read_that_fails_keeps_the_old_list_and_says_why() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    std::fs::rename(tmp.path().join(".git"), tmp.path().join("moved")).unwrap();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(
        shown.contains("git 저장소가 아닙니다") && shown.contains("D  gone.txt"),
        "{shown}"
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.compare.is_none());
    assert!(app.status.as_ref().unwrap().contains("저장소가 아닙니다"));
    std::fs::rename(tmp.path().join("moved"), tmp.path().join(".git")).unwrap();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    assert!(!screen(&mut app, 120, 24).contains("저장소가 아닙니다"));
}

#[test]
fn a_reload_during_a_read_follows_it_and_the_pane_keeps_its_repository() {
    let Some(tmp) = changed() else { return };
    let reads = Arc::new(AtomicUsize::new(0));
    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate_rx);
    let mut app = app_at(tmp.path());
    let count = Arc::clone(&reads);
    let run: crate::git_run::Run = Arc::new(move |args, _, _| {
        if args.iter().any(|a| a == "rev-parse") {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(30));
        }
        Err(crate::gitstat::RunError::Missing)
    });
    app.git_reader = Some(Arc::new(crate::git_run::Reader::new(run, None)));
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    for _ in 0..5 {
        press(&mut app, KeyCode::Char('r'));
    }
    gate_tx.send(()).unwrap();
    wait_for(&mut app, "the second read", |_| {
        reads.load(Ordering::SeqCst) == 2
    });
    gate_tx.send(()).unwrap();
    loaded(&mut app);
    assert_eq!(reads.load(Ordering::SeqCst), 2, "five asked for, one made");

    // the panel moves on, the pane does not
    let other = tempfile::tempdir().unwrap();
    let mut app = open(tmp.path());
    app.panels[0].cwd = other.path().to_path_buf();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    shows(&mut app, 120, 24, "D  gone.txt");
}

#[test]
fn a_repository_without_changes_and_one_before_its_first_commit() {
    let Some(tmp) = repo() else { return };
    let mut app = open(tmp.path());
    let shown = screen(&mut app, 120, 24);
    assert!(
        shown.contains("변경 없음") && shown.contains("main (첫 커밋 전)"),
        "{shown}"
    );
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Down);
    assert!(app.compare.is_none() && app.git.is_some());
    write(tmp.path(), "f", "1\n");
    commit_all(tmp.path(), "1");
    git(tmp.path(), &["checkout", "-q", "--detach"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("HEAD 분리됨"), "{shown}");
}

#[test]
fn full_screen_shows_what_the_status_bar_would_say() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    stand_on(&mut app, "gone.txt · 바뀜");
    press(&mut app, KeyCode::Char('f'));
    press_e(&mut app);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("지워진 파일 · "), "{shown}");
}

/// A path is git's bytes: nothing in it draws over the screen.
#[cfg(unix)]
#[test]
fn control_characters_in_a_name_are_not_drawn() {
    let Some(tmp) = repo() else { return };
    write(tmp.path(), "a\u{1b}[31mb\nc", "1\n");
    let mut app = open(tmp.path());
    let shown = screen(&mut app, 120, 24);
    assert!(!shown.contains('\u{1b}'), "{shown}");
    assert!(shown.contains("[31mb"), "{shown}");
}

/// Where a link leads is found out by a worker: the disk may not answer.
/// Whatever is typed meanwhile, the answer is not for that.
#[test]
fn what_is_typed_while_a_file_is_looked_at_drops_the_editor() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    app.editor_vars = (None, Some("vim".into()));
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    press(&mut app, KeyCode::Char('e'));
    assert!(!app.has_pending_edit(), "nothing yet: a worker looks");
    press(&mut app, KeyCode::Up);
    loaded(&mut app);
    app.tick();
    assert!(!app.has_pending_edit());
    // a window over the pane
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    press(&mut app, KeyCode::Char('e'));
    let other = Dialog::danger_choice("x", vec![], "a", "b");
    app.dialog = Some((other, PendingAction::GitEdit(tmp.path().into())));
    loaded(&mut app);
    app.tick();
    app.dialog = None;
    app.tick();
    assert!(!app.has_pending_edit());
    // the last key of a paste: the answer comes when that is over
    app.burst = true;
    press(&mut app, KeyCode::Char('e'));
    app.burst = false;
    loaded(&mut app);
    app.tick();
    assert!(!app.has_pending_edit());
    assert!(app.status.as_ref().unwrap().contains("한꺼번에"));
    press_e(&mut app);
    assert!(app.has_pending_edit());
}

/// The lists are from before the read that failed: they are not gone by.
#[test]
fn after_a_failed_read_o_and_e_say_why_like_enter() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    app.editor_vars = (None, Some("vim".into()));
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    std::fs::write(tmp.path().join(".git/index"), "no index").unwrap();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    let cwd = app.panels[0].cwd.clone();
    for key in ['o', 'e'] {
        press(&mut app, KeyCode::Char(key));
        loaded(&mut app);
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains("git 오류"), "{key}: {said}");
        assert!(!app.has_pending_edit());
    }
    assert_eq!(app.panels[0].cwd, cwd);
}

/// macOS hands out names in parts (NFD), and a commit may hold them so.
#[test]
fn the_filter_finds_hangul_however_it_is_stored() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    let apart = "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}";
    write(d, "a", "1\n");
    commit_all(d, &format!("{apart} one"));
    write(d, "a", "2\n");
    commit_all(d, "other");
    git(d, &["branch", &format!("{apart}-b")]);
    write(d, "a", "3\n");
    git(d, &["stash", "push", "-q", "-m", "other"]);
    write(d, "a", "3\n");
    git(d, &["stash", "push", "-q", "-m", &format!("{apart} s")]);
    write(d, &format!("{apart}.txt"), "1\n");
    write(d, "other.txt", "1\n");
    let mut app = open(d);
    for list in ['g', 'h', 'b', 's'] {
        press(&mut app, KeyCode::Char(list));
        loaded(&mut app);
        for text in ["한글", apart] {
            type_str(&mut app, "/");
            type_str(&mut app, text);
            press(&mut app, KeyCode::Enter);
            let rows = app.git.as_ref().unwrap().rows_for_test();
            assert_eq!(rows, 1, "{list} {text}");
            press(&mut app, KeyCode::Esc);
        }
    }
}

#[test]
fn a_long_branch_name_leaves_the_filter_in_the_title() {
    let Some(tmp) = changed() else { return };
    git(tmp.path(), &["switch", "-q", "-c", &"long-".repeat(12)]);
    let mut app = open(tmp.path());
    type_str(&mut app, "/gone");
    press(&mut app, KeyCode::Enter);
    let shown = screen(&mut app, 40, 20);
    assert!(shown.lines().next().unwrap().contains("/gone"), "{shown}");
}

#[test]
fn e_works_in_full_screen_and_on_a_narrow_one() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    app.editor_vars = (None, Some("vim".into()));
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    screen(&mut app, 60, 20);
    assert!(app.tool_full());
    press_e(&mut app);
    assert!(app.has_pending_edit(), "narrow");
    app.pending_edit = None;
    screen(&mut app, 120, 24);
    press(&mut app, KeyCode::Char('f'));
    press_e(&mut app);
    assert!(app.has_pending_edit(), "full");
}

/// The menu is a window of its own: the editor does not start over it, and
/// its letters are not typed into a question.
#[test]
fn the_menu_opened_while_a_file_is_looked_at_drops_the_editor() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    app.editor_vars = (None, Some("vim".into()));
    stand_on(&mut app, "한글 이름.txt · 추적 안 함");
    press(&mut app, KeyCode::Char('e'));
    type_str(&mut app, "\\");
    assert!(app.leader.is_some());
    loaded(&mut app);
    app.tick();
    press(&mut app, KeyCode::Esc);
    app.tick();
    assert!(!app.has_pending_edit());
}

/// A question that comes late is guarded like one that comes at once: what
/// was typed before it was there does not answer it.
#[cfg(unix)]
#[test]
fn a_late_question_is_not_answered_by_what_was_typed_ahead() {
    let Some(tmp) = changed() else { return };
    std::os::unix::fs::symlink("../no/such", tmp.path().join("z-away")).unwrap();
    let mut app = open(tmp.path());
    stand_on(&mut app, "z-away · 추적 안 함");
    press_e(&mut app);
    assert!(app.dialog.is_some());
    assert_eq!(app.held_no, Some(KeyCode::Char('e')));
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && !app.has_pending_edit());
}

/// A key held on a slow disk waits for the answer to its first press.
#[test]
fn a_held_key_does_not_look_again() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    let pane = app.git.as_mut().unwrap();
    let go = pane.look_for_test(crate::git_view::Outcome::Notice("the first".into()));
    pane.asked_by = Some(KeyCode::Char('e'));
    let held =
        KeyEvent::new_with_kind(KeyCode::Char('e'), KeyModifiers::NONE, KeyEventKind::Repeat);
    app.handle_key(held);
    drop(go);
    loaded(&mut app);
    assert_eq!(app.status.as_deref(), Some("the first"));
}

/// Before git 2.34 `gpg.format=ssh` stops every command: its words are shown.
#[test]
fn what_an_old_git_says_of_a_setting_is_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_at(tmp.path());
    let run: crate::git_run::Run = Arc::new(move |_, _, _| {
        Ok(crate::gitstat::Done {
            code: Some(128),
            out: Vec::new(),
            truncated: false,
            err: b"fatal: unsupported value for gpg.format: ssh\n".to_vec(),
        })
    });
    app.git_reader = Some(Arc::new(crate::git_run::Reader::new(run, None)));
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    shows(&mut app, 120, 24, "unsupported value for gpg.format: ssh");
}

#[test]
fn the_mouse_goes_to_a_row_of_the_git_window() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    super::mouse::rows_take_the_cursor(&mut app, 4);
}

// ---- what does not work now is dim, and says why (HDIR-431)

#[cfg(test)]
mod why_not {
    use super::*;
    use crate::leader::Cmd::{self, Action as Act, Key, Letter};

    const CMDS: [Cmd; 8] = [
        Key(2),
        Key(7),
        Key(8),
        Letter('c'),
        Letter('m'),
        Letter('u'),
        Act(Action::ShowFolder),
        Act(Action::Edit),
    ];
    const NOTHING: &str = "커서에 항목이 없음";
    const READING: &str = "목록을 읽는 중: 잠시 뒤에 다시";
    const SWITCH: &str = "브랜치 전환은 브랜치 목록(b), 꺼내기는 stash 목록(s)에서만 됨";

    #[track_caller]
    fn check(app: &App, state: &str, want: [Option<&str>; 8]) {
        for (cmd, want) in CMDS.iter().zip(want) {
            let got = app.why_not_cmd(Context::Git, *cmd);
            assert_eq!(got.as_deref(), want, "{state}: {cmd:?}");
        }
        for cmd in [
            Key(5),
            Letter('g'),
            Letter('h'),
            Act(Action::Filter),
            Act(Action::Quit),
        ] {
            assert_eq!(app.why_not_cmd(Context::Git, cmd), None, "{state}: {cmd:?}");
        }
    }

    fn open(dir: &std::path::Path) -> App {
        let mut app = app_at(dir);
        app.panel_action(Action::Git);
        app
    }

    #[test]
    fn why_not_the_git_menu_table() {
        let Some(repo) = repo() else {
            return;
        };
        write(repo.path(), "a.txt", "one\n");
        commit_all(repo.path(), "first");
        let mut app = open(repo.path());
        let r = Some(READING);
        check(&app, "loading", [r, r, r, r, r, Some(SWITCH), r, r]);
        loaded(&mut app);
        let n = Some(NOTHING);
        let stage = Some("stage할 바뀐 파일이 없음 (추적 안 하는 파일은 그 줄이나 제목에서 t)");
        check(&app, "clean", [n, stage, n, None, None, Some(SWITCH), n, n]);
        // the history: a commit is no file
        press(&mut app, KeyCode::Char('h'));
        loaded(&mut app);
        let st = Some("stage와 커밋은 변경 목록(g)에서만 됨");
        check(
            &app,
            "history",
            [
                st,
                st,
                Some("버리기는 변경(g)과 stash(s) 목록에서만 됨"),
                st,
                st,
                Some(SWITCH),
                Some("파일 목록에서만 됨: Enter로 들어가기"),
                Some("편집은 변경 목록에서만 됨"),
            ],
        );

        write(repo.path(), "a.txt", "two\n");
        let mut app = open(repo.path());
        loaded(&mut app);
        check(
            &app,
            "changed",
            [None, None, None, None, None, Some(SWITCH), None, None],
        );
        app.git.as_mut().unwrap().writing = Some(String::new());
        let w = Some("앞의 일이 아직 끝나지 않음 (Esc 멈춤)");
        check(&app, "writing", [w, w, w, w, w, Some(SWITCH), None, None]);
    }

    #[test]
    fn why_not_the_git_menu_where_no_repository_opens() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = open(tmp.path());
        loaded(&mut app);
        let r = Some("이 폴더는 git 저장소가 아닙니다");
        check(&app, "no repository", [r, r, r, r, r, Some(SWITCH), r, r]);
    }

    /// The window was closed and opened again while its git ran.
    #[test]
    fn why_not_the_git_menu_while_the_git_before_runs() {
        let Some(repo) = repo() else {
            return;
        };
        write(repo.path(), "a.txt", "one\n");
        commit_all(repo.path(), "first");
        write(repo.path(), "a.txt", "two\n");
        let mut app = crate::app::tests::git_pane_writes::open(repo.path());
        press(&mut app, KeyCode::Char('t'));
        assert!(app.git_write.running());
        app.git.as_mut().unwrap().writing = None;
        let got = app.why_not_cmd(Context::Git, Key(2));
        assert_eq!(got.as_deref(), Some("앞의 git이 아직 끝나지 않음"));
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.status, got);
        crate::app::tests::git_pane_writes::done(&mut app);
    }

    #[test]
    fn why_not_a_dim_git_entry_only_says_why_and_a_bright_one_works() {
        let Some(repo) = repo() else {
            return;
        };
        write(repo.path(), "a.txt", "one\n");
        commit_all(repo.path(), "first");
        let mut app = open(repo.path());
        loaded(&mut app);
        for (key, cmd) in [
            ('t', Key(2)),
            ('a', Key(7)),
            ('d', Key(8)),
            ('u', Letter('u')),
            ('o', Act(Action::ShowFolder)),
            ('e', Act(Action::Edit)),
        ] {
            let why = app.why_not_cmd(Context::Git, cmd);
            assert!(why.is_some(), "{key}");
            app.status = None;
            press(&mut app, KeyCode::Char('\\'));
            press(&mut app, KeyCode::Char(key));
            assert_eq!(app.status, why, "{key}");
            assert!(app.dialog.is_none() && app.git.is_some(), "{key}");
        }
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char('m'));
        assert!(app.dialog.is_some(), "the remote is asked about");
    }
}
