//! Getting a repository from an address in the Git pane (HDIR-555). The
//! addresses are folders in temp folders, or servers that a test starts.

use super::git_pane::{app_at, changed, later, loaded, screen, shows, wait_for};
use super::git_pane_push::wants_a_login;
use super::git_pane_writes::{done, open, says};
use super::*;
use crate::git_do::Writer;
use crate::git_run::testrepo::{commit_all, repo, write};

/// A repository `x` in a temp folder, and an app whose panels are in an empty
/// folder beside it, with the pane open.
fn beside() -> Option<(TempDir, String, App)> {
    let from = repo()?;
    write(from.path(), "a.txt", "one\n");
    commit_all(from.path(), "one");
    let tmp = tempfile::tempdir().unwrap();
    let at = tmp.path().join("x");
    let mut cmd = std::process::Command::new("git");
    cmd.envs(crate::gitstat::testgit::alone());
    cmd.args(["clone", "-q", "--bare", "--"])
        .arg(from.path())
        .arg(&at);
    assert!(cmd.status().unwrap().success());
    let into = tmp.path().join("into");
    std::fs::create_dir(&into).unwrap();
    let app = pane_at(&into);
    Some((tmp, at.to_str().unwrap().into(), app))
}

fn pane_at(dir: &std::path::Path) -> App {
    let mut app = app_at(dir);
    app.git_writer = Some(Arc::new(Writer::alone(Duration::from_secs(20))));
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    app
}

fn types(app: &mut App, text: &str) {
    later(app);
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
    later(app);
}

/// What is in the input that is open.
fn typed(app: &App) -> &str {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => value,
        other => panic!("no input: {:?}", other.is_some()),
    }
}

/// `n`, the address, and Enter twice: the name is offered.
fn clone(app: &mut App, address: &str) {
    press(app, KeyCode::Char('n'));
    types(app, address);
    press(app, KeyCode::Enter);
    later(app);
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "{}", says(app));
}

fn at_cursor(app: &App) -> String {
    let entry = app.active_panel().current().unwrap();
    entry.os_name.to_string_lossy().into_owned()
}

#[test]
fn n_gets_a_repository_and_shows_it() {
    let Some((_tmp, at, mut app)) = beside() else {
        return;
    };
    // a folder without a repository says what to do
    shows(&mut app, 120, 24, "이 폴더는 git 저장소가 아닙니다");
    shows(&mut app, 120, 24, "n: 주소에서 저장소 받기 (clone)");
    press(&mut app, KeyCode::Char('n'));
    shows(&mut app, 120, 24, "git clone");
    types(&mut app, &format!("git clone {at}"));
    press(&mut app, KeyCode::Enter);
    // its name, and where it goes
    assert_eq!(typed(&app), "x");
    shows(&mut app, 120, 24, "into");
    assert!(!app.git_write.running());
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    settle(&mut app);
    assert!(says(&app).contains("clone함: x"), "{}", says(&app));
    let new = app.panels[0].cwd.join("x");
    assert!(new.join("a.txt").exists());
    assert_eq!(at_cursor(&app), "x");
    // the pane goes on to it
    loaded(&mut app);
    let top = app.git.as_ref().unwrap().top().unwrap();
    assert!(crate::platform::same_dir(top, &new), "{top:?}");
    assert!(!app.has_pending_monitor());
}

#[test]
fn another_name_can_be_given() {
    let Some((_tmp, at, mut app)) = beside() else {
        return;
    };
    press(&mut app, KeyCode::Char('n'));
    types(&mut app, &at);
    press(&mut app, KeyCode::Enter);
    types(&mut app, " 둘");
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert!(
        app.panels[0].cwd.join("x 둘/a.txt").exists(),
        "{}",
        says(&app)
    );
}

/// The pane that is about a repository stays with it; that the new one goes
/// into a repository is told before.
#[test]
fn a_repository_on_screen_stays_there() {
    let Some((_tmp, at, _)) = beside() else {
        return;
    };
    let around = changed().unwrap();
    let mut app = open(around.path());
    let top = app.git.as_ref().unwrap().top().cloned();
    press(&mut app, KeyCode::Char('n'));
    types(&mut app, &at);
    press(&mut app, KeyCode::Enter);
    shows(&mut app, 120, 24, "저장소 안");
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    loaded(&mut app);
    assert!(app.panels[0].cwd.join("x/a.txt").exists());
    assert_eq!(app.git.as_ref().unwrap().top(), top.as_ref());
    // it is a new line in the changes
    shows(&mut app, 120, 24, "x/");
}

#[test]
fn what_is_no_address_or_name_is_told_and_can_be_mended() {
    let Some((_tmp, at, mut app)) = beside() else {
        return;
    };
    press(&mut app, KeyCode::Char('n'));
    types(&mut app, "ext::sh x");
    press(&mut app, KeyCode::Enter);
    assert_eq!(typed(&app), "ext::sh x");
    assert!(says(&app).contains("git-remote-ext"), "{}", says(&app));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && !app.git_write.running());
    press(&mut app, KeyCode::Char('n'));
    types(&mut app, &at);
    press(&mut app, KeyCode::Enter);
    types(&mut app, "/y");
    press(&mut app, KeyCode::Enter);
    assert_eq!(typed(&app), "x/y");
    assert!(!says(&app).is_empty() && !app.git_write.running());
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && !app.git_write.running());
    // one that is there
    std::fs::create_dir(app.panels[0].cwd.join("x")).unwrap();
    clone(&mut app, &at);
    done(&mut app);
    assert!(says(&app).contains("이미 있음: x"), "{}", says(&app));
    assert_eq!(
        std::fs::read_dir(app.panels[0].cwd.join("x"))
            .unwrap()
            .count(),
        0
    );
}

/// Only where a new folder can be made here: git runs on this computer.
#[test]
fn a_panel_that_is_no_folder_of_this_computer_gets_none() {
    let Some((_tmp, _at, mut app)) = beside() else {
        return;
    };
    let (cwd, local) = (app.panels[0].cwd.clone(), app.panels[0].location.clone());
    super::why_not::server(&mut app, 0, true);
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none());
    assert!(says(&app).contains("이 컴퓨터"), "{}", says(&app));
    let list = crate::feed::ListSession::new(cwd.clone(), "*.txt".into(), false, None);
    app.panels[0].location = Location::List(Arc::new(list));
    app.panels[0].cwd = cwd;
    app.status = None;
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none() && says(&app).contains("이 컴퓨터"));
    app.panels[0].location = local;
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_some());
}

#[test]
fn the_menu_has_it_and_the_keys_name_it() {
    let Some((_tmp, _at, mut app)) = beside() else {
        return;
    };
    // the first of the keys where nothing else can be done
    let shown = screen(&mut app, 120, 24);
    let foot = shown.lines().rev().find(|l| l.contains("Esc")).unwrap();
    assert!(
        foot.contains("n clone") && !foot.contains("커밋"),
        "{shown}"
    );
    press(&mut app, KeyCode::Char('\\'));
    shows(&mut app, 120, 24, "clone");
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_some());
    press(&mut app, KeyCode::Esc);
    // with Hangul on, `n` comes as a jamo
    press(&mut app, KeyCode::Char('ㅜ'));
    assert!(app.dialog.is_none() && app.hangul_notice.is_some());
}

/// It is asked for where git can ask: in a terminal hdir leaves its screen,
/// and the window version opens its box.
#[test]
fn a_login_gets_the_terminal_after_the_first_try() {
    use super::box_tests::{box_shows, hit, starts_git, types as types_there};
    let Some((_tmp, _at, mut app)) = beside() else {
        return;
    };
    clone(&mut app, &wants_a_login());
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    assert!(app.fail_box.is_empty(), "nothing has failed yet");
    assert_eq!(std::fs::read_dir(&app.panels[0].cwd).unwrap().count(), 0);

    let Some((_tmp, _at, mut app)) = beside() else {
        return;
    };
    app.log_in_without_a_terminal();
    starts_git(&mut app);
    clone(&mut app, &wants_a_login());
    wait_for(&mut app, "the box's turn", |a| a.has_pending_monitor());
    assert!(app.work_in_a_box());
    box_shows(&mut app, "Username for");
    box_shows(&mut app, "git: clone");
    types_there(&mut app, "me");
    hit(&mut app, KeyCode::Enter);
    box_shows(&mut app, "Password for");
    types_there(&mut app, "geheim");
    hit(&mut app, KeyCode::Enter);
    wait_for(&mut app, "end of git", |a| a.box_waits_for_a_key());
    let shown = screen(&mut app, 80, 24);
    assert!(shown.contains("Authentication failed"), "{shown}");
    assert!(!shown.contains("geheim"), "{shown}");
    hit(&mut app, KeyCode::Enter);
    wait_for(&mut app, "end of the box", |a| !a.box_is_open());
    assert!(!app.has_pending_monitor() && !app.git_write.running());
    let (boxes, _) = app.fail_box.take();
    assert_eq!(boxes.len(), 1);
    assert!(!format!("{boxes:?}").contains("geheim"), "{boxes:?}");
    assert_eq!(std::fs::read_dir(&app.panels[0].cwd).unwrap().count(), 0);
}

/// What an address logs in with is in no box and no record.
#[test]
fn a_failure_is_told_without_the_login_of_the_address() {
    let Some((_tmp, _at, mut app)) = beside() else {
        return;
    };
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = server.local_addr().unwrap();
    drop(server);
    clone(&mut app, &format!("http://me:geheim@{nobody}/x.git"));
    done(&mut app);
    let (boxes, _) = app.fail_box.take();
    assert_eq!(boxes.len(), 1);
    let shown = format!("{boxes:?} {}", says(&app));
    assert!(shown.contains("clone하지 못함"), "{shown}");
    assert!(!shown.contains("geheim"), "{shown}");
}

/// A server that never answers: hdir stays usable, and says so on the way
/// out; Esc stops it.
#[test]
fn a_clone_goes_on_without_the_pane_and_can_be_stopped() {
    let Some((_tmp, _at, mut app)) = beside() else {
        return;
    };
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/x", server.local_addr().unwrap());
    clone(&mut app, &at);
    let (_held, _) = server.accept().unwrap();
    later(&mut app);
    app.tick();
    shows(&mut app, 120, 24, "clone하는 중");
    // the pane may go
    app.panel_action(Action::Git);
    assert!(app.git.is_none() && app.git_write.writes());
    app.request_quit();
    assert!(app.running);
    shows(&mut app, 120, 24, "git clone");
    app.quit_block.close();
    app.dialog = None;
    // and come back
    app.panel_action(Action::Git);
    loaded(&mut app);
    app.tick();
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialog.is_none(), "one at a time");
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_some());
    later(&mut app);
    press(&mut app, KeyCode::Char('y'));
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert!(
        says(&app).starts_with("멈춤: clone하지 않음"),
        "{}",
        says(&app)
    );
}

/// One that ends while the user is elsewhere does not move the cursor.
#[test]
fn the_cursor_stays_where_the_user_went_on() {
    let Some((_tmp, at, mut app)) = beside() else {
        return;
    };
    std::fs::write(app.panels[0].cwd.join("mine"), "").unwrap();
    app.panels[0].reload();
    cursor_to(&mut app, "mine");
    clone(&mut app, &at);
    app.panel_action(Action::Git);
    assert!(app.git.is_none());
    wait_for(&mut app, "the end", |a| !a.git_write.running());
    settle(&mut app);
    assert!(says(&app).contains("clone함: x"), "{}", says(&app));
    assert_eq!(at_cursor(&app), "mine");
    assert!(app.git.is_none());
}

#[test]
fn submodules_and_a_login_that_is_kept_are_told() {
    use crate::git_clone::Cloned;
    let told = |login, submodules| {
        super::super::git_clone_glue::cloned(&Cloned {
            path: "/a/x".into(),
            login,
            submodules,
        })
    };
    assert_eq!(told(false, false), "clone함: x");
    assert!(told(false, true).contains("git submodule update --init"));
    assert!(told(true, false).contains(".git/config"));
}

/// Text that lands in the pane by mistake connects to nowhere: `n` in it
/// opens nothing, and the last Enter of an address that was pasted with more
/// than one is no answer to the second question.
#[test]
fn a_paste_starts_no_clone() {
    let Some((_tmp, at, mut app)) = beside() else {
        return;
    };
    let paste = |app: &mut App, text: &str| {
        app.burst = true;
        for c in text.chars() {
            let code = match c {
                '\r' => KeyCode::Enter,
                c => KeyCode::Char(c),
            };
            press(app, code);
        }
        app.burst = false;
    };
    paste(&mut app, "n");
    assert!(app.dialog.is_none() && !says(&app).is_empty());
    press(&mut app, KeyCode::Char('n'));
    later(&mut app);
    paste(&mut app, &format!("{at}\r\r"));
    assert!(!app.git_write.running());
    assert_eq!(typed(&app), "x");
    later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert!(says(&app).contains("clone함: x"), "{}", says(&app));
}
