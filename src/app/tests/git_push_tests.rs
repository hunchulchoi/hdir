//! Pushing from the Git pane (HDIR-329 3). The remotes are bare repositories
//! in a temp folder.

use super::git_pane::{later, screen, shows, wait_for};
use super::git_pane_writes::{done, hit, open, says};
use super::*;
use crate::git_run::testrepo::{commit_all, repo, write};
use crate::gitstat::testgit::{alone, git};

fn with_remotes(count: usize) -> Option<(TempDir, Vec<TempDir>)> {
    let tmp = repo()?;
    write(tmp.path(), "a", "1");
    commit_all(tmp.path(), "one");
    git(tmp.path(), &["branch", "-M", "main"]);
    let bare = |i| {
        let bare = tempfile::tempdir().unwrap();
        git(bare.path(), &["init", "-q", "--bare"]);
        let at = bare.path().to_str().unwrap();
        git(tmp.path(), &["remote", "add", &format!("r{i}"), at]);
        bare
    };
    let all = (0..count).map(bare).collect();
    Some((tmp, all))
}

fn there(dir: &TempDir) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.envs(alone()).arg("-C").arg(dir.path());
    let out = cmd.args(["for-each-ref", "--format=%(refname) %(subject)"]);
    String::from_utf8(out.output().unwrap().stdout).unwrap()
}

fn answer(app: &mut App, code: KeyCode) {
    later(app);
    press(app, code);
}

#[test]
fn m_asks_and_then_pushes_in_the_terminal() {
    let Some((tmp, bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    hit(&mut app, 'm');
    let shown = screen(&mut app, 120, 24);
    for text in ["새 브랜치 main", "폴더입니다", "one", "[ 취소 ]"] {
        assert!(shown.contains(text), "no {text:?} in\n{shown}");
    }
    // Cancel is chosen
    answer(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && !app.git_write.running());
    assert_eq!(says(&app), "취소: push하지 않음");
    hit(&mut app, 'm');
    answer(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_some(), "y only picks it");
    answer(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    assert_eq!(there(&bare[0]), "");
    app.run_monitor(|f| Ok(f()));
    assert!(says(&app).contains("push함: main → r0"), "{}", says(&app));
    assert_eq!(there(&bare[0]), "refs/heads/main one\n");
    done(&mut app);
    hit(&mut app, 'm');
    assert!(says(&app).contains("보낼 커밋이 없음"), "{}", says(&app));
}

/// What the repository's settings start is named after the first question.
#[test]
fn the_programs_of_the_push_are_named_before_it() {
    let Some((tmp, bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    let key = "remote.r0.receivepack";
    git(tmp.path(), &["config", key, "./tools/rp --k=geheim"]);
    app.git.as_mut().unwrap().reload();
    done(&mut app);
    // (looking at it is a question of its own)
    press(&mut app, KeyCode::Enter);
    answer(&mut app, KeyCode::Char('y'));
    answer(&mut app, KeyCode::Enter);
    done(&mut app);
    hit(&mut app, 'm');
    answer(&mut app, KeyCode::Char('y'));
    answer(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the question", |a| a.dialog.is_some());
    let shown = screen(&mut app, 120, 24);
    for text in ["push하면 git이", "./tools/rp (이 저장소 안)"] {
        assert!(shown.contains(text), "no {text:?} in\n{shown}");
    }
    assert!(!shown.contains("geheim"), "{shown}");
    answer(&mut app, KeyCode::Esc);
    assert_eq!(there(&bare[0]), "");
}

/// Without a terminal git could not ask for a password.
#[test]
fn the_window_version_does_not_push_yet() {
    let Some((tmp, bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    app.batch_login = true;
    press(&mut app, KeyCode::Char('m'));
    assert!(app.dialog.is_none() && !app.git_write.running());
    assert!(says(&app).contains("아직 push하지"), "{}", says(&app));
    assert_eq!(there(&bare[0]), "");
}

/// With Hangul on, `m` comes as a jamo: the box says so, and pushes nothing.
#[test]
fn a_jamo_in_the_place_of_m_is_told() {
    let Some((tmp, _bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    press(&mut app, KeyCode::Char('ㅡ'));
    assert!(app.dialog.is_none() && !app.git_write.running());
    assert!(app.hangul_notice.is_some());
}

/// By the menu, with one panel on a narrow screen.
#[test]
fn the_menu_has_it_and_a_narrow_screen_shows_it() {
    let Some((tmp, _bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    screen(&mut app, 60, 24);
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('m'));
    done(&mut app);
    shows(&mut app, 60, 24, "새 브랜치 main");
    shows(&mut app, 60, 24, "[ push ]");
    // the screen gets lower than the question: no yes to what is not seen
    answer(&mut app, KeyCode::Char('y'));
    screen(&mut app, 60, 12);
    answer(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && !app.git_write.running());
    screen(&mut app, 60, 24);
    answer(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    // and none is asked where it does not fit
    screen(&mut app, 60, 9);
    hit(&mut app, 'm');
    assert!(app.dialog.is_none());
    assert!(says(&app).contains("너무 작아"), "{}", says(&app));
}

/// Narrower than the question was made for: its text wraps again, and there
/// is no yes until the screen is as wide as before.
#[test]
fn a_narrower_screen_wraps_the_push_question_and_takes_no_yes() {
    let Some((tmp, _bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    screen(&mut app, 100, 24);
    hit(&mut app, 'm');
    // the last words of two long lines
    let ends = ["실행됩니다.", "기준입니다."];
    for width in [100, 50] {
        let shown = screen(&mut app, width, 24);
        for text in ends {
            assert!(shown.contains(text), "{width}: no {text:?} in\n{shown}");
        }
    }
    answer(&mut app, KeyCode::Char('y'));
    answer(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some() && !app.git_write.running());
    assert!(says(&app).contains("너무 작아"), "{}", says(&app));
    screen(&mut app, 100, 24);
    answer(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none());
}

#[test]
fn one_of_several_remotes_is_picked_first() {
    let Some((tmp, bare)) = with_remotes(2) else {
        return;
    };
    let mut app = open(tmp.path());
    hit(&mut app, 'm');
    shows(&mut app, 120, 24, "[ r0 ] [ r1 ] [ 취소 ]");
    later(&mut app);
    press(&mut app, KeyCode::Left);
    answer(&mut app, KeyCode::Enter);
    done(&mut app);
    shows(&mut app, 120, 24, "r1에 새 브랜치 main");
    answer(&mut app, KeyCode::Char('y'));
    answer(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    app.run_monitor(|f| Ok(f()));
    assert_eq!(there(&bare[0]), "");
    assert_eq!(there(&bare[1]), "refs/heads/main one\n");
}

/// A login in an address is not on the screen; all the addresses are.
#[test]
fn the_question_names_every_address_without_its_login() {
    let Some((tmp, _bare)) = with_remotes(1) else {
        return;
    };
    for address in ["https://me:geheim@one.invalid/x", "ssh://git@two.invalid/x"] {
        git(
            tmp.path(),
            &["config", "--add", "remote.r0.pushurl", address],
        );
    }
    let mut app = open(tmp.path());
    hit(&mut app, 'm');
    let shown = screen(&mut app, 120, 24);
    for text in [
        "주소 2곳",
        "…@one.invalid/x",
        "git@two.invalid/x",
        "받아 오는 주소와 다릅니다",
    ] {
        assert!(shown.contains(text), "no {text:?} in\n{shown}");
    }
    assert!(
        !shown.contains("geheim") && !shown.contains("me:"),
        "{shown}"
    );
    answer(&mut app, KeyCode::Esc);
}
