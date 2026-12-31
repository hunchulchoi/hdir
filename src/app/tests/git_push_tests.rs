//! Pushing from the Git pane (HDIR-329 3). The remotes are bare repositories
//! in a temp folder.

use super::git_pane::{later, screen, shows, wait_for};
use super::git_pane_writes::{done, open, says};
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

/// `m`, and push in the box.
fn ask_push(app: &mut App) {
    talk(app, 'p');
}

fn talk(app: &mut App, letter: char) {
    press(app, KeyCode::Char('m'));
    shows(app, 120, 24, "fetch(f)");
    answer(app, KeyCode::Char(letter));
    // (one that waits for the terminal is not done)
    wait_for(app, "the question or the terminal", |a| {
        a.dialog.is_some() || a.has_pending_monitor() || !a.git_write.running()
    });
}

#[test]
fn m_asks_and_then_pushes_in_the_terminal() {
    let Some((tmp, bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    ask_push(&mut app);
    let shown = screen(&mut app, 120, 24);
    for text in ["새 브랜치 main", "폴더입니다", "one", "[ 취소 ]"] {
        assert!(shown.contains(text), "no {text:?} in\n{shown}");
    }
    // Cancel is chosen
    answer(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && !app.git_write.running());
    assert_eq!(says(&app), "취소: push하지 않음");
    ask_push(&mut app);
    answer(&mut app, KeyCode::Char('y'));
    assert!(app.dialog.is_some(), "y only picks it");
    answer(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    assert_eq!(there(&bare[0]), "");
    app.run_monitor(|f| Ok(f()));
    assert!(says(&app).contains("push함: main → r0"), "{}", says(&app));
    assert_eq!(there(&bare[0]), "refs/heads/main one\n");
    done(&mut app);
    ask_push(&mut app);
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
    ask_push(&mut app);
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

/// The window version: a worker does what asks nothing, and no box opens.
#[test]
fn the_window_version_pushes_and_pulls_without_a_terminal() {
    let Some((tmp, bare)) = with_remotes(1) else {
        return;
    };
    let mut app = open(tmp.path());
    app.batch_login = true;
    ask_push(&mut app);
    answer(&mut app, KeyCode::Char('y'));
    answer(&mut app, KeyCode::Enter);
    done(&mut app);
    assert!(says(&app).contains("push함: main → r0"), "{}", says(&app));
    assert_eq!(there(&bare[0]), "refs/heads/main one\n");

    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    let mut app = open(tmp.path());
    app.batch_login = true;
    for (letter, want) in [('f', "합칠 커밋 1개"), ('l', "pull함: main")] {
        talk(&mut app, letter);
        assert!(!app.has_pending_monitor());
        done(&mut app);
        assert!(says(&app).contains(want), "{}", says(&app));
    }
    assert!(tmp.path().join("b").exists());
}

/// A server on this computer that wants a login.
pub(super) fn wants_a_login() -> String {
    use std::io::{Read as _, Write as _};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/x", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for client in server.incoming() {
            let Ok(mut client) = client else { return };
            let mut asked = Vec::new();
            let mut part = [0; 1024];
            while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                match client.read(&mut part) {
                    Ok(n) if n > 0 => asked.extend_from_slice(&part[..n]),
                    _ => break,
                }
            }
            let _ = client.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    at
}

/// git ends where nobody can answer it; then it asks in the box. The login is
/// no good here, which is told as in a terminal.
#[test]
fn a_login_is_asked_for_in_the_box_of_the_window() {
    use super::box_tests::{box_shows, hit, starts_git, types};
    let Some((tmp, _bare)) = with_remotes(1) else {
        return;
    };
    git(tmp.path(), &["config", "remote.r0.url", &wants_a_login()]);
    let mut app = open(tmp.path());
    app.log_in_without_a_terminal();
    starts_git(&mut app);
    for (letter, title) in [('f', "git: 받기"), ('p', "git: push")] {
        talk(&mut app, letter);
        if letter == 'p' {
            answer(&mut app, KeyCode::Char('y'));
            answer(&mut app, KeyCode::Enter);
        }
        wait_for(&mut app, "the box's turn", |a| a.has_pending_monitor());
        assert!(app.fail_box.is_empty(), "nothing has failed yet");
        assert!(app.work_in_a_box());
        box_shows(&mut app, "Username for");
        box_shows(&mut app, title);
        types(&mut app, "me");
        hit(&mut app, KeyCode::Enter);
        box_shows(&mut app, "Password for");
        types(&mut app, "geheim");
        hit(&mut app, KeyCode::Enter);
        super::shell_tests::until(&mut app, |a| a.box_waits_for_a_key());
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("Authentication failed"), "{shown}");
        assert!(!shown.contains("geheim"), "{shown}");
        hit(&mut app, KeyCode::Enter);
        super::shell_tests::until(&mut app, |a| !a.box_is_open());
        // (it is not asked again and again)
        assert!(!app.has_pending_monitor() && !app.git_write.running());
        let (boxes, _) = app.fail_box.take();
        assert_eq!(boxes.len(), 1);
        assert!(!format!("{boxes:?}").contains("geheim"), "{boxes:?}");
        done(&mut app);
    }
}

/// Closing the box at its question ends git, and hdir's end ends all: the
/// second half of a pull does not begin then.
#[test]
fn a_fetch_in_the_box_is_given_up_with_it() {
    use super::box_tests::{box_shows, starts_git};
    for (shown, quits) in [(false, false), (true, false), (true, true)] {
        let Some((tmp, _bare)) = with_remotes(1) else {
            return;
        };
        git(tmp.path(), &["config", "remote.r0.url", &wants_a_login()]);
        let mut app = open(tmp.path());
        app.log_in_without_a_terminal();
        match shown {
            true => starts_git(&mut app),
            false => app.shell_start = Arc::new(|_| Err("a program starts".into())),
        }
        talk(&mut app, 'f');
        wait_for(&mut app, "the box's turn", |a| a.has_pending_monitor());
        assert!(app.work_in_a_box());
        if !shown {
            // closed while hdir looks at all again: git does not start
            app.request_quit();
            super::shell_tests::until(&mut app, |a| !a.box_is_open());
            assert_eq!(says(&app), "멈춤: 받지 않음");
            continue;
        }
        box_shows(&mut app, "Username for");
        if quits {
            app.terminate();
            app.finish_box();
        } else {
            app.request_quit();
            app.request_quit();
            super::shell_tests::until(&mut app, |a| !a.box_is_open());
        }
        assert!(!app.box_is_open() && !app.git_write.running());
        assert_eq!(app.running, !quits);
        assert!(says(&app).contains("멈춤"), "{}", says(&app));
    }
}

/// hdir ends as the first half of a pull does: the files stay.
#[test]
fn a_pull_goes_no_further_once_hdir_ends() {
    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    let mut app = open(tmp.path());
    talk(&mut app, 'l');
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    app.quitting = true;
    app.run_monitor(|f| Ok(f()));
    assert!(!app.git_write.running() && app.git_write.job.is_none());
    assert!(says(&app).contains("합치지 않음"), "{}", says(&app));
    assert!(!tmp.path().join("b").exists());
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
    shows(&mut app, 60, 24, "[ 취소 ]");
    answer(&mut app, KeyCode::Char('p'));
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
    app.start_git_write(crate::git_do::Order::push(Default::default()));
    done(&mut app);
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
    // asked on a 100-column screen (as `talk` does, at that width)
    press(&mut app, KeyCode::Char('m'));
    shows(&mut app, 100, 24, "fetch(f)");
    answer(&mut app, KeyCode::Char('p'));
    wait_for(&mut app, "the question", |a| {
        a.dialog.is_some() || !a.git_write.running()
    });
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
    ask_push(&mut app);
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
    ask_push(&mut app);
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

/// Another one pushes a new `b` to the remote that `main` follows.
fn with_news() -> Option<(TempDir, Vec<TempDir>)> {
    let (tmp, bare) = with_remotes(1)?;
    let d = tmp.path();
    git(d, &["push", "-q", "-u", "r0", "main"]);
    git(d, &["switch", "-q", "-c", "other"]);
    write(d, "b", "new");
    commit_all(d, "theirs");
    let at = bare[0].path().to_str().unwrap();
    git(d, &["push", "-q", at, "other:main"]);
    git(d, &["switch", "-q", "main"]);
    git(d, &["branch", "-D", "other"]);
    Some((tmp, bare))
}

fn in_the_terminal(app: &mut App) {
    wait_for(app, "the terminal", |a| a.has_pending_monitor());
    app.run_monitor(|f| Ok(f()));
    done(app);
}

#[test]
fn a_fetch_from_the_box_tells_what_is_new() {
    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    let mut app = open(tmp.path());
    // Cancel is chosen
    press(&mut app, KeyCode::Char('m'));
    answer(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && !app.git_write.running());
    assert!(!app.has_pending_monitor());
    talk(&mut app, 'f');
    in_the_terminal(&mut app);
    assert!(says(&app).contains("합칠 커밋 1개"), "{}", says(&app));
    assert!(!tmp.path().join("b").exists());
}

#[test]
fn a_pull_from_the_box_goes_through_to_the_files() {
    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    let mut app = open(tmp.path());
    talk(&mut app, 'l');
    in_the_terminal(&mut app);
    assert!(
        says(&app).contains("pull함: main ← r0/main (커밋 1개)"),
        "{}",
        says(&app)
    );
    assert!(tmp.path().join("b").exists());
    talk(&mut app, 'l');
    in_the_terminal(&mut app);
    assert!(says(&app).contains("이미 최신"), "{}", says(&app));
}

#[test]
fn a_pull_leaves_what_it_would_write_over() {
    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    write(tmp.path(), "b", "mine");
    let mut app = open(tmp.path());
    talk(&mut app, 'l');
    in_the_terminal(&mut app);
    shows(&mut app, 120, 30, "합치지 못함");
    let kept = std::fs::read_to_string(tmp.path().join("b")).unwrap();
    assert_eq!(kept, "mine");
}

#[test]
fn a_pull_of_two_histories_says_so() {
    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    write(tmp.path(), "c", "ours");
    commit_all(tmp.path(), "ours");
    let mut app = open(tmp.path());
    talk(&mut app, 'l');
    in_the_terminal(&mut app);
    // (whole on a screen of this width)
    let told = "갈라짐(여기만 1, 원격만 1). 터미널에서 merge나 rebase";
    shows(&mut app, 100, 24, told);
    assert!(!tmp.path().join("b").exists());
}

/// With Hangul on, the letters of the box come as jamo.
#[test]
fn a_jamo_in_the_box_starts_nothing() {
    let Some((tmp, _bare)) = with_news() else {
        return;
    };
    let mut app = open(tmp.path());
    for jamo in ['ㄹ', 'ㅣ', 'ㅔ'] {
        press(&mut app, KeyCode::Char('m'));
        answer(&mut app, KeyCode::Char(jamo));
        assert!(!app.git_write.running() && !app.has_pending_monitor());
        assert!(app.hangul_notice.is_some(), "{jamo}");
        press(&mut app, KeyCode::Esc);
        while app.dialog.is_some() {
            answer(&mut app, KeyCode::Esc);
        }
    }
}

/// The yes is kept for the address. (Nothing connects in here.)
#[cfg(windows)]
#[test]
fn a_shared_folder_is_asked_about_once() {
    let Some((tmp, _bare)) = with_remotes(1) else {
        return;
    };
    let address = "//srv.invalid/share/x";
    git(tmp.path(), &["config", "remote.r0.url", address]);
    let conf = tempfile::tempdir().unwrap();
    let mut app = open(tmp.path());
    app.config_dir = Some(conf.path().into());
    // (the lines are cut for the width there is when it opens)
    press(&mut app, KeyCode::Char('m'));
    screen(&mut app, 60, 24);
    answer(&mut app, KeyCode::Char('f'));
    wait_for(&mut app, "the question", |a| a.dialog.is_some());
    let shown = screen(&mut app, 60, 24);
    for text in [address, "내가 누구인지", "[ 취소 ]"] {
        assert!(shown.contains(text), "no {text:?} in\n{shown}");
    }
    // Cancel is chosen
    answer(&mut app, KeyCode::Enter);
    assert_eq!(says(&app), "취소: 받지 않음");
    assert!(!app.git_write.running());
    for asked in [true, false] {
        talk(&mut app, 'f');
        assert_eq!(app.dialog.is_some(), asked);
        if asked {
            answer(&mut app, KeyCode::Char('y'));
            answer(&mut app, KeyCode::Enter);
        }
        wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
        app.git_write.sign = None;
        // (as if hdir was started again)
        app = open(tmp.path());
        app.config_dir = Some(conf.path().into());
    }
    // the yes was for that address
    let other = "//srv.invalid/other/x";
    git(tmp.path(), &["config", "remote.r0.url", other]);
    talk(&mut app, 'f');
    shows(&mut app, 120, 24, other);
    answer(&mut app, KeyCode::Esc);
    let kept = std::fs::read_to_string(conf.path().join("git-share.toml")).unwrap();
    assert!(kept.contains(address), "{kept}");
}
