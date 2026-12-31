//! Staging from the Git pane (HDIR-329 2a).

use super::git_pane::{app_at, changed, loaded, screen, shows, stand_on, wait_for};
use super::*;
use crate::git_do::{Order, Writer};
use crate::git_run::testrepo::{commit_all, repo, write};
use crate::gitstat::testgit::{alone, git};
use std::path::Path;

/// The app with the pane open, and a git that writes.
pub(super) fn open(dir: &Path) -> App {
    open_with(dir, crate::git_run::testrepo::reader())
}

fn open_with(dir: &Path, reader: crate::git_run::Reader) -> App {
    let mut app = app_at(dir);
    app.git_reader = Some(Arc::new(reader));
    // no test waits for what comes after this time. (Not much longer: on a Mac
    // the signal to stop can come in the middle of a `fork` of a hook, and what
    // is born then does not get it and runs on until then.)
    app.git_writer = Some(Arc::new(Writer::alone(Duration::from_secs(20))));
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    app
}

/// Until git and the read after it are over, or a question is there.
pub(super) fn done(app: &mut App) {
    wait_for(app, "git", |a| {
        a.dialog.is_some() || !a.git_write.running() && a.git.as_ref().is_none_or(|p| !p.loading())
    });
}

pub(super) fn hit(app: &mut App, c: char) {
    press(app, KeyCode::Char(c));
    done(app);
}

/// Yes to a question, once it takes an answer: `y` only picks it.
fn yes(app: &mut App) {
    super::git_pane::later(app);
    press(app, KeyCode::Char('y'));
    assert!(app.dialog.is_some());
    super::git_pane::later(app);
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
}

fn short(dir: &Path) -> Vec<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.envs(alone()).arg("-C").arg(dir);
    // (a status that writes the index would run the hook)
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.args(["-c", "core.quotePath=false", "status", "--short"]);
    let out = String::from_utf8(cmd.output().unwrap().stdout).unwrap();
    out.lines().map(String::from).collect()
}

pub(super) fn says(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

#[cfg(unix)]
fn may_run(path: &Path) {
    crate::testutil::make_script(path);
}

#[cfg(not(unix))]
fn may_run(_: &Path) {}

/// `a`, `b`, `c` changed; nothing of the repository would run.
fn three() -> Option<TempDir> {
    let tmp = repo()?;
    for text in ["1\n", "22\n"] {
        for name in ["a", "b", "c"] {
            write(tmp.path(), name, text);
        }
        if text == "1\n" {
            commit_all(tmp.path(), "one");
        }
    }
    Some(tmp)
}

#[test]
fn t_stages_a_file_after_the_other_and_takes_it_back() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    app.burst = true;
    for c in "ta ".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    app.burst = false;
    assert!(!app.git_write.running(), "a paste stages nothing");
    assert_eq!(short(tmp.path()), [" M a", " M b", " M c"]);
    // the cursor starts at a file, not at the heading
    hit(&mut app, 't');
    assert_eq!(
        short(tmp.path()),
        ["M  a", " M b", " M c"],
        "{}",
        says(&app)
    );
    assert_eq!(says(&app), "stage함: a");
    // and goes on to the next one
    press(&mut app, KeyCode::Char(' '));
    done(&mut app);
    assert_eq!(short(tmp.path()), ["M  a", "M  b", " M c"]);
    stand_on(&mut app, "a · stage됨");
    press(&mut app, KeyCode::F(2));
    done(&mut app);
    assert_eq!(short(tmp.path()), [" M a", "M  b", " M c"]);
    assert_eq!(says(&app), "stage에서 뺌: a");
}

#[test]
fn a_stages_what_is_tracked_and_a_heading_all_below_it() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    let mut app = open(d);
    hit(&mut app, 'a');
    assert_eq!(
        short(d),
        [
            "D  gone.txt",
            "M  src/a.rs",
            "?? notes/",
            "?? \"한글 이름.txt\""
        ]
    );
    assert_eq!(says(&app), "stage함: 파일 2개");
    hit(&mut app, 'a');
    assert!(says(&app).contains("바뀐 파일이 없음"), "{}", says(&app));
    // the heading of what is staged: all of it back
    press(&mut app, KeyCode::Home);
    shows(&mut app, 120, 24, "stage됨 2개 모두");
    hit(&mut app, 't');
    assert_eq!(
        short(d),
        [
            " D gone.txt",
            " M src/a.rs",
            "?? notes/",
            "?? \"한글 이름.txt\""
        ]
    );
}

#[test]
fn only_what_the_filter_shows_is_staged() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    type_str(&mut app, "/b");
    press(&mut app, KeyCode::Enter);
    hit(&mut app, 'a');
    assert_eq!(short(tmp.path()), [" M a", "M  b", " M c"]);
}

/// The list was cut: all of a group is only what was read.
#[test]
fn all_of_a_cut_list_is_told_to_be_a_part() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    app.git.as_mut().unwrap().partial_for_test(0);
    hit(&mut app, 'a');
    assert!(says(&app).contains("보이는 것만"), "{}", says(&app));
}

#[test]
fn the_menu_has_both_for_terminals_without_f_keys() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    type_str(&mut app, "\\t");
    done(&mut app);
    assert_eq!(short(tmp.path())[0], "M  a");
    type_str(&mut app, "\\a");
    done(&mut app);
    assert_eq!(short(tmp.path()), ["M  a", "M  b", "M  c"]);
}

#[test]
fn typed_in_hangul_nothing_is_staged_and_it_is_told() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    press(&mut app, KeyCode::Char('ㅅ'));
    assert!(app.hangul_notice.is_some());
    assert!(!app.git_write.running());
    assert_eq!(short(tmp.path()), [" M a", " M b", " M c"]);
}

/// A folder is one line; which files are in it is told first.
#[test]
fn a_folder_asks_with_the_names_in_it() {
    let Some(tmp) = changed() else { return };
    let d = tmp.path();
    write(d, "notes/.env", "secret\n");
    let mut app = open(d);
    stand_on(&mut app, "notes · 추적 안 함");
    hit(&mut app, 't');
    let shown = screen(&mut app, 80, 24);
    assert!(
        shown.contains("notes/.env") && shown.contains("notes/x"),
        "{shown}"
    );
    assert!(shown.contains("파일 2개"), "{shown}");
    // a bare Enter is no
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && !app.git_write.running());
    assert!(says(&app).contains("바꾸지 않음"));
    assert!(short(d).contains(&"?? notes/".to_string()));
    hit(&mut app, 't');
    yes(&mut app);
    done(&mut app);
    assert!(
        short(d).contains(&"A  notes/.env".to_string()),
        "{:?}",
        short(d)
    );
}

/// Each question is asked on its own, and the answers before it are kept.
#[test]
fn a_folder_with_cloud_files_asks_about_the_download_too() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    write(d, "new/far", "1\n");
    let mut app = open_with(d, crate::git_run::testrepo::reader_away("far"));
    hit(&mut app, 't');
    yes(&mut app);
    done(&mut app);
    shows(&mut app, 80, 24, "내려받지 않은 파일 1개");
    yes(&mut app);
    done(&mut app);
    assert_eq!(short(d), ["A  new/far"], "{}", says(&app));
}

#[test]
fn what_would_run_is_asked_once_and_kept_apart_from_looking() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    write(
        d,
        ".git/hooks/post-index-change",
        "#!/bin/sh\necho x >> hooked\n",
    );
    may_run(&d.join(".git/hooks/post-index-change"));
    git(d, &["config", "filter.up.clean", "TOKEN=s3cret ./tools/up"]);
    let conf = tempfile::tempdir().unwrap();
    let start = || {
        let mut app = app_at(d);
        app.config_dir = Some(conf.path().to_path_buf());
        app.git_writer = Some(Arc::new(Writer::alone(Duration::from_secs(20))));
        screen(&mut app, 120, 24);
        app.panel_action(Action::Git);
        loaded(&mut app);
        app
    };
    let mut app = start();
    // to look at it is one question
    press(&mut app, KeyCode::Enter);
    yes(&mut app);
    done(&mut app);
    if app.git.as_ref().unwrap().asks() {
        panic!("{}", screen(&mut app, 120, 24));
    }
    // to change it another one
    hit(&mut app, 't');
    for (w, h) in [(80, 24), (40, 24), (60, 18)] {
        let shown = screen(&mut app, w, h);
        assert!(shown.contains("post-index-change"), "{shown}");
        assert!(!shown.contains("s3cret"), "{shown}");
    }
    // how to see the values stays also where the box is cut
    for (w, h) in [(80, 24), (60, 18)] {
        let shown = screen(&mut app, w, h);
        assert!(shown.contains("--show-origin"), "{shown}");
    }
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("filter.up.clean → ./tools/up (이 저장소 안)"),
        "{shown}"
    );
    assert!(shown.contains("git config --list --show-origin"), "{shown}");
    assert!(shown.contains("확인하지 못합니다"), "{shown}");
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert!(app.dialog.is_none());
    assert_eq!(short(d), [" M a", " M b", " M c"]);
    assert!(!d.join("hooked").exists() && !conf.path().join("git-write.toml").exists());
    hit(&mut app, 't');
    yes(&mut app);
    done(&mut app);
    assert!(
        short(d).contains(&"M  a".to_string()),
        "{:?} {}",
        short(d),
        says(&app)
    );
    assert!(d.join("hooked").exists());
    // not asked again, also not by another hdir
    let mut app = start();
    stand_on(&mut app, "b · 바뀜");
    hit(&mut app, 't');
    assert!(app.dialog.is_none(), "{}", screen(&mut app, 100, 30));
    assert!(short(d).contains(&"M  b".to_string()));
    // until the hook is another one
    write(
        d,
        ".git/hooks/post-index-change",
        "#!/bin/sh\necho y >> hooked\n",
    );
    hit(&mut app, 't');
    assert!(app.dialog.is_some());
}

#[test]
fn what_changed_since_is_read_again_and_not_staged() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    let mut app = open(d);
    write(d, "a", "333\n");
    hit(&mut app, 't');
    assert!(says(&app).contains("다시 누르세요: a"), "{}", says(&app));
    assert_eq!(short(d), [" M a", " M b", " M c"]);
    hit(&mut app, 't');
    assert_eq!(short(d), ["M  a", " M b", " M c"]);
}

#[test]
fn a_lock_is_told_in_a_window_also_over_the_full_screen() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    let mut app = open(d);
    write(d, ".git/index.lock", "");
    press(&mut app, KeyCode::Char('f'));
    hit(&mut app, 't');
    let shown = screen(&mut app, 100, 24);
    assert!(
        shown.contains("다른 git") && shown.contains("index.lock"),
        "{shown}"
    );
    assert!(d.join(".git/index.lock").exists());
}

#[test]
fn a_submodule_and_the_other_lists_say_why_not() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    write(d, "sub/f", "1\n");
    git(&d.join("sub"), &["init", "-q", "-b", "main"]);
    commit_all(&d.join("sub"), "one");
    git(d, &["add", "sub"]);
    git(d, &["commit", "-q", "-m", "sub"]);
    write(d, "sub/f", "2\n");
    commit_all(&d.join("sub"), "two");
    let mut app = open(d);
    stand_on(&mut app, "sub · ");
    hit(&mut app, 't');
    assert!(says(&app).contains("하위 저장소"), "{}", says(&app));
    // together with others it is left out
    hit(&mut app, 'a');
    assert!(
        says(&app).contains("하위 저장소 1개는 하지 않음"),
        "{}",
        says(&app)
    );
    assert_eq!(short(d).iter().filter(|l| l.starts_with("M ")).count(), 3);
    for list in ['h', 'b', 's'] {
        press(&mut app, KeyCode::Char(list));
        loaded(&mut app);
        // (`a` in the branches and the stashes makes one)
        for c in ['t', 'a'].into_iter().filter(|c| list == 'h' || *c != 'a') {
            press(&mut app, KeyCode::Char(c));
            assert!(says(&app).contains("변경 목록"), "{list}{c} {}", says(&app));
            assert!(!app.git_write.running());
        }
    }
}

/// What is shown is from before: nothing of it is staged.
#[test]
fn a_list_that_is_not_read_yet_or_failed_stages_nothing() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    let mut app = open(d);
    press(&mut app, KeyCode::Char('r'));
    press(&mut app, KeyCode::Char('t'));
    assert!(says(&app).contains("읽는 중") && !app.git_write.running());
    loaded(&mut app);
    std::fs::rename(d.join(".git"), d.join("git")).unwrap();
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    for c in ['t', 'a'] {
        press(&mut app, KeyCode::Char(c));
        assert!(says(&app).contains("저장소"), "{}", says(&app));
        assert!(!app.git_write.running());
    }
}

/// A filter that waits until the file `go` is there, a minute at most: a test
/// that fails leaves it running.
#[cfg(unix)]
fn slow() -> Option<(TempDir, App)> {
    let wait = "echo 'half way' >&2; touch .git/began; for i in $(seq 1200); do [ -e .git/go ] && break; sleep 0.05; done; cat";
    slow_with(wait)
}

#[cfg(unix)]
fn slow_with(wait: &str) -> Option<(TempDir, App)> {
    let tmp = three()?;
    let d = tmp.path();
    write(d, ".git/info/attributes", "a filter=slow\n");
    git(d, &["config", "filter.slow.clean", wait]);
    let mut app = open(d);
    press(&mut app, KeyCode::Enter);
    yes(&mut app);
    done(&mut app);
    stand_on(&mut app, "a · 바뀜");
    hit(&mut app, 't');
    yes(&mut app);
    let began = d.join(".git/began");
    wait_for(&mut app, "the filter", move |_| began.exists());
    super::git_pane::later(&mut app);
    app.tick();
    Some((tmp, app))
}

#[cfg(unix)]
#[test]
fn a_git_that_changes_the_repository_refuses_the_quit_and_x_stops_it() {
    let Some((tmp, mut app)) = slow() else { return };
    super::git_pane::later(&mut app);
    app.settings.confirm_quit = false;
    // (F10 closes the pane that has the focus)
    app.panel_action(Action::Quit);
    let shot = screen(&mut app, 100, 30);
    assert!(app.running && shot.contains("git 저장소 바꾸기"), "{shot}");
    assert!(!shot.contains("w 작업 목록"), "{shot}");
    press(&mut app, KeyCode::Char('X'));
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Left);
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the quit", |a| !a.running);
    assert_eq!(short(tmp.path()), [" M a", " M b", " M c"]);
}

#[cfg(unix)]
#[test]
fn a_slow_one_shows_what_it_says_and_esc_asks_to_stop_it() {
    let Some((tmp, mut app)) = slow() else { return };
    super::git_pane::later(&mut app);
    wait_for(&mut app, "the line", |a| {
        super::git_pane::later(a);
        a.tick();
        screen(a, 100, 24).contains("half way")
    });
    let shown = screen(&mut app, 100, 24);
    assert!(
        shown.contains("stage하는 중") && shown.contains("Esc 멈춤"),
        "{shown}"
    );
    // another one waits its turn
    press(&mut app, KeyCode::Char('a'));
    assert!(says(&app).contains("끝나지 않음"), "{}", says(&app));
    // quitting asks, whatever the setting
    app.settings.confirm_quit = false;
    assert!(app.quit_cuts_short());
    press(&mut app, KeyCode::Esc);
    let shown = screen(&mut app, 100, 24);
    assert!(shown.contains("멈출까요"), "{shown}");
    // Enter goes on with it
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.git_write.running() && app.git.is_some());
    press(&mut app, KeyCode::Esc);
    yes(&mut app);
    done(&mut app);
    assert!(says(&app).contains("멈춤"), "{}", says(&app));
    assert_eq!(short(tmp.path()), [" M a", " M b", " M c"]);
    assert!(!tmp.path().join(".git/index.lock").exists());
}

#[cfg(unix)]
#[test]
fn it_goes_on_when_the_pane_is_closed_and_the_question_goes_when_it_ends() {
    let Some((tmp, mut app)) = slow() else { return };
    super::git_pane::later(&mut app);
    app.tick();
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_some());
    write(tmp.path(), ".git/go", "");
    wait_for(&mut app, "the end", |a| !a.git_write.running());
    assert!(app.dialog.is_none(), "nothing is left to stop");
    done(&mut app);
    assert_eq!(short(tmp.path())[0], "M  a");
    // and one closed before its end
    std::fs::remove_file(tmp.path().join(".git/go")).unwrap();
    std::fs::remove_file(tmp.path().join(".git/began")).unwrap();
    write(tmp.path(), "a", "4444\n");
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    stand_on(&mut app, "a · 바뀜");
    press(&mut app, KeyCode::Char('t'));
    let began = tmp.path().join(".git/began");
    wait_for(&mut app, "the filter", move |_| began.exists());
    press(&mut app, KeyCode::Char('q'));
    assert!(app.git.is_none() && app.git_write.running());
    write(tmp.path(), ".git/go", "");
    wait_for(&mut app, "the end", |a| !a.git_write.running());
    assert_eq!(says(&app), "stage함: a");
}

/// The hook runs after the index was written: stopped there, it is staged.
#[cfg(unix)]
#[test]
fn stopped_after_the_change_it_does_not_say_that_nothing_changed() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    let hook = d.join(".git/hooks/post-index-change");
    write(
        d,
        ".git/hooks/post-index-change",
        "#!/bin/sh\ntouch .git/began\nsleep 60\n",
    );
    may_run(&hook);
    let mut app = open(d);
    hit(&mut app, 't');
    yes(&mut app);
    let began = d.join(".git/began");
    wait_for(&mut app, "the hook", move |_| began.exists());
    app.stop_git_write();
    done(&mut app);
    assert_eq!(short(d), ["M  a", " M b", " M c"]);
    assert!(says(&app).contains("멈춤"), "{}", says(&app));
    assert!(!says(&app).contains("바꾸지 않음"), "{}", says(&app));
}

/// A question that waits behind a window is about what was asked before.
#[test]
fn a_question_does_not_come_after_a_newer_order() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    stand_on(&mut app, "notes · 추적 안 함");
    press(&mut app, KeyCode::Char('t'));
    // the menu is open when the answer comes
    press(&mut app, KeyCode::Char('\\'));
    wait_for(&mut app, "the answer", |a| !a.git_write.running());
    assert!(app.dialog.is_none() && app.leader.is_some());
    press(&mut app, KeyCode::Char('a'));
    done(&mut app);
    assert!(app.dialog.is_none(), "{}", screen(&mut app, 100, 24));
    assert!(says(&app).starts_with("stage함"), "{}", says(&app));
}

#[cfg(unix)]
#[test]
fn quitting_stops_it_and_leaves_no_lock() {
    let Some((tmp, mut app)) = slow() else { return };
    let mut said = Vec::new();
    let clean = app.quit_jobs(Duration::from_secs(20), &mut said);
    assert!(clean, "{}", String::from_utf8_lossy(&said));
    assert!(!tmp.path().join(".git/index.lock").exists());
    assert_eq!(short(tmp.path()), [" M a", " M b", " M c"]);
}

#[test]
fn the_hint_tells_the_keys_at_every_width() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    for width in [80, 100, 200] {
        press(&mut app, KeyCode::Char('f'));
        let shown = screen(&mut app, width, 24);
        press(&mut app, KeyCode::Char('f'));
        assert!(shown.contains("t stage"), "{width}\n{shown}");
    }
    // on a heading there is nothing for Enter
    press(&mut app, KeyCode::Home);
    let shown = screen(&mut app, 40, 24);
    assert!(
        shown.contains("t stage · c 커밋 · m 원격 · Esc 닫기"),
        "{shown}"
    );
    assert!(!shown.contains("차이 보기"), "{shown}");
}

/// A key that would only be refused is not named.
#[test]
fn the_hint_leaves_out_the_keys_that_do_nothing_here() {
    let Some(tmp) = two_branches() else { return };
    let mut app = open(tmp.path());
    branches(&mut app);
    let shown = screen(&mut app, 160, 24);
    assert!(!shown.contains("m 원격"), "{shown}");
    let Some(tmp) = super::git_pane::odd() else {
        return;
    };
    let mut app = open(tmp.path());
    let shown = screen(&mut app, 160, 24);
    assert!(shown.contains("Enter 믿고 열기 · "), "{shown}");
    for key in [
        "t stage",
        "c 커밋",
        "m 원격",
        "d 버리기",
        "e 편집",
        "o 패널",
    ] {
        assert!(!shown.contains(key), "{key}\n{shown}");
    }
}

#[test]
fn the_hint_has_commit_and_remote_at_every_width() {
    use crate::i18n::{Lang, with_lang};
    for (lang, keys) in [
        (Lang::Ko, ["c 커밋", "m 원격", "\\ 메뉴", "Esc 닫기"]),
        (Lang::En, ["c commit", "m remote", "\\ menu", "Esc close"]),
    ] {
        with_lang(lang, || {
            let Some(tmp) = three() else { return };
            let mut app = open(tmp.path());
            // the whole screen, then its place beside the files, where the
            // way to them has the room of the menu
            for (widths, keys) in [
                (&[60, 80, 100, 160][..], &keys[..]),
                (&[100, 160][..], &keys[..2]),
            ] {
                press(&mut app, KeyCode::Char('f'));
                for &width in widths {
                    for key in [KeyCode::Home, KeyCode::Down] {
                        press(&mut app, key);
                        for want in keys {
                            shows(&mut app, width, 24, want);
                        }
                    }
                }
            }
            // on what is staged `t` takes more room
            press(&mut app, KeyCode::Char('a'));
            done(&mut app);
            press(&mut app, KeyCode::Down);
            for want in keys {
                shows(&mut app, 60, 24, want);
            }
            for want in &keys[..2] {
                shows(&mut app, 40, 24, want);
            }
        });
    }
}

/// Nothing of it is left behind when hdir is gone.
#[cfg(unix)]
#[test]
fn quitting_ends_a_filter_that_does_not_listen() {
    let stubborn = "trap '' TERM; touch .git/began; \
        for i in $(seq 600); do echo >> .git/alive; sleep 0.1; done";
    let Some((tmp, mut app)) = slow_with(stubborn) else {
        return;
    };
    let mut said = Vec::new();
    // (long before git's own time is up, see [`open_with`])
    app.quit_jobs(Duration::from_secs(1), &mut said);
    let alive = || std::fs::read(tmp.path().join(".git/alive")).unwrap().len();
    // (the kill may take a moment longer than hdir waits)
    let start = Instant::now();
    loop {
        let then = alive();
        std::thread::sleep(Duration::from_secs(1));
        if alive() == then {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "it still runs");
    }
}

/// The app at `dir` with a folder for the record; press `t` on `a`, say yes
/// to all, and give what the box shows and what is on the disk.
fn failed(dir: &Path) -> (String, String) {
    let conf = tempfile::tempdir().unwrap();
    let mut app = app_at(dir);
    app.config_dir = Some(conf.path().to_path_buf());
    app.git_writer = Some(Arc::new(Writer::alone(Duration::from_secs(20))));
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    if app.git.as_ref().unwrap().asks() {
        press(&mut app, KeyCode::Enter);
        yes(&mut app);
        done(&mut app);
    }
    stand_on(&mut app, "a · 바뀜");
    hit(&mut app, 't');
    if app.dialog.is_some() {
        yes(&mut app);
        done(&mut app);
    }
    let boxes: Vec<String> = (app.fail_box.waiting())
        .map(|f| format!("{}\n{}", f.summary, f.details.join("\n")))
        .collect();
    assert_eq!(boxes.len(), 1, "{}", says(&app));
    assert!(app.flush_failure_log(Duration::from_secs(60)));
    let kept = crate::failure_log::folder(conf.path()).join("failures.jsonl");
    (boxes.concat(), std::fs::read_to_string(kept).unwrap())
}

/// A line of it that looks like git's own is not told from git's.
#[test]
fn what_a_filter_writes_is_shown_and_not_kept_on_the_disk() {
    for line in ["TOKEN=abc", "error: TOKEN=abc", "fatal: TOKEN=abc"] {
        let Some(tmp) = three() else { return };
        let d = tmp.path();
        write(d, ".git/f.sh", &format!("echo '{line}' >&2\nexit 1\n"));
        write(d, ".git/info/attributes", "a filter=no\n");
        git(d, &["config", "filter.no.clean", "sh .git/f.sh"]);
        git(d, &["config", "filter.no.required", "true"]);
        let (shown, kept) = failed(d);
        assert!(shown.contains("TOKEN=abc"), "{shown}");
        assert!(!kept.contains("TOKEN"), "{kept}");
        assert!(kept.contains("종료 코드 128"), "{kept}");
        assert!(kept.contains("화면에서만 보임"), "{kept}");
    }
}

/// (git does not mind how that hook ends: this one ends git.)
#[cfg(unix)]
#[test]
fn what_a_hook_writes_is_shown_and_not_kept_on_the_disk() {
    for line in ["TOKEN=abc", "error: TOKEN=abc"] {
        let Some(tmp) = three() else { return };
        let d = tmp.path();
        let hook = ".git/hooks/post-index-change";
        let text = format!("#!/bin/sh\necho '{line}' >&2\nkill -9 $PPID\n");
        write(d, hook, &text);
        may_run(&d.join(hook));
        let (shown, kept) = failed(d);
        assert!(shown.contains("TOKEN=abc"), "{shown}");
        assert!(!kept.contains("TOKEN"), "{kept}");
    }
}

/// What git says when it may not write into `.git/objects`: until 2.97, and
/// since 2.98.
#[cfg(unix)]
const NO_OBJECTS: [&str; 2] = [
    "insufficient permission",
    "unable to create temporary object directory",
];

#[cfg(unix)]
#[test]
fn what_git_itself_says_is_kept_where_nothing_else_runs() {
    use std::os::unix::fs::PermissionsExt;
    // its words begin with `error:` for the one, with `fatal:` for the other
    for (folder, below, says) in [
        (".git/objects", true, &NO_OBJECTS[..]),
        (".git", false, &["Unable to create"][..]),
    ] {
        let Some(tmp) = three() else { return };
        let d = tmp.path();
        let folder = d.join(folder);
        let mut all = vec![folder.clone()];
        if below {
            // (not the lock that git's maintenance holds for a moment)
            let inside = (std::fs::read_dir(&folder).unwrap()).map(|e| e.unwrap().path());
            all.extend(inside.filter(|p| p.is_dir()));
        }
        let set = |mode| {
            for dir in &all {
                std::fs::set_permissions(dir, PermissionsExt::from_mode(mode)).unwrap();
            }
        };
        set(0o555);
        // (root may write all the same)
        let root = std::fs::write(folder.join("x"), "").is_ok();
        let told = (!root).then(|| failed(d));
        set(0o755);
        if let Some((shown, kept)) = told {
            let said = says.iter().find(|s| shown.contains(**s));
            assert!(said.is_some_and(|s| kept.contains(s)), "{shown}\n{kept}");
        }
    }
}

/// git had failed, and hdir ends before that was told.
#[test]
fn a_failure_that_comes_as_hdir_quits_is_told_and_kept() {
    use crate::git_do::{End, Job, Order, Verb};
    let (tmp, mut app) = fixture();
    let conf = tempfile::tempdir().unwrap();
    app.config_dir = Some(conf.path().to_path_buf());
    let order = Order::of(Verb::Stage);
    let work = |_: &Order, _: &crate::git_do::Progress| End::Failed {
        why: "TOKEN=abc".into(),
        said: vec!["TOKEN=abc".into()],
        record: "code 9".into(),
    };
    let top = tmp.path().to_path_buf();
    app.git_write.job = Some(Job::start(order, top, Instant::now(), work));
    let mut said = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(60), &mut said));
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("TOKEN=abc"), "{said}");
    assert!(app.flush_failure_log(Duration::from_secs(60)));
    let kept = crate::failure_log::folder(conf.path()).join("failures.jsonl");
    let kept = std::fs::read_to_string(kept).unwrap();
    assert!(kept.contains("code 9") && !kept.contains("TOKEN"), "{kept}");
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// `a` of [`three`] staged, somebody to commit as, and the pane open.
pub(super) fn to_commit() -> Option<(TempDir, App)> {
    let tmp = three()?;
    let d = tmp.path();
    git(d, &["config", "user.name", "t"]);
    git(d, &["config", "user.email", "t@t"]);
    git(d, &["add", "a"]);
    let app = open(d);
    Some((tmp, app))
}

fn subjects(dir: &Path) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.envs(alone()).arg("-C").arg(dir);
    let out = cmd.args(["log", "--format=%s"]).output().unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// `c`, and the form that comes.
pub(super) fn form(app: &mut App) {
    press(app, KeyCode::Char('c'));
    wait_for(app, "the form", |a| a.git_write.form.is_some());
}

#[test]
fn c_opens_a_form_and_its_button_commits() {
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    let shown = screen(&mut app, 80, 24);
    assert!(shown.contains("파일 1개 · main"), "{shown}");
    // (from here on the clock stands still)
    super::git_pane::later(&mut app);
    // letters are text here, Hangul too, and open no menu
    typed(&mut app, "한글 x\\q");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    // too soon after the key before
    press(&mut app, KeyCode::Enter);
    assert!(app.git_write.form.is_some());
    super::git_pane::later(&mut app);
    // nor one of several that were read at once
    app.burst = true;
    press(&mut app, KeyCode::Enter);
    assert!(app.git_write.form.is_some());
    app.burst = false;
    press(&mut app, KeyCode::Enter);
    assert!(app.git_write.form.is_none() && app.git_write.running());
    done(&mut app);
    assert!(says(&app).contains("커밋함: "), "{}", says(&app));
    assert!(says(&app).contains("파일 1개"), "{}", says(&app));
    assert_eq!(subjects(tmp.path()), "한글 x\\q\none\n");
    assert_eq!(short(tmp.path()), [" M b", " M c"]);
    // the text went with it
    git(tmp.path(), &["add", "b"]);
    form(&mut app);
    assert!(!screen(&mut app, 80, 24).contains("한글 x"));
}

#[test]
fn what_was_typed_is_there_again_after_escape_and_after_a_hook_said_no() {
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    let hook = tmp.path().join(".git/hooks/pre-commit");
    write(
        tmp.path(),
        ".git/hooks/pre-commit",
        "#!/bin/sh\necho 'not so' >&2\nexit 1\n",
    );
    may_run(&hook);
    form(&mut app);
    assert!(screen(&mut app, 80, 24).contains("훅: pre-commit"));
    typed(&mut app, "first try");
    press(&mut app, KeyCode::Esc);
    assert!(app.git_write.form.is_none() && app.git.is_some());
    form(&mut app);
    assert!(screen(&mut app, 80, 24).contains("first try"));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    // the hook is asked about
    yes(&mut app);
    done(&mut app);
    assert!(says(&app).contains("not so"), "{}", says(&app));
    assert!(!app.fail_box.is_empty());
    assert_eq!(subjects(tmp.path()), "one\n");
    app.fail_box.clear();
    form(&mut app);
    assert!(screen(&mut app, 80, 24).contains("first try"));
}

#[test]
fn with_nothing_staged_there_is_no_form_but_the_reason() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    hit(&mut app, 'c');
    assert!(app.git_write.form.is_none());
    assert!(says(&app).contains("stage된 파일이 없음"), "{}", says(&app));
}

#[test]
fn a_tab_in_a_paste_is_text_and_leaves_the_field_no_more() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    typed(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    app.burst = true;
    typed(&mut app, "if a {");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "b");
    app.burst = false;
    let open = app.git_write.form.as_ref().unwrap();
    assert_eq!(open.form.draft().body, "if a {\n        b");
}

#[test]
fn the_form_waits_until_the_pane_has_the_keys_and_then_has_them_all() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    press(&mut app, KeyCode::Char('c'));
    // the job list over the window has the keys
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
    assert!(app.job_list.is_some());
    wait_for(&mut app, "git", |a| !a.git_write.running());
    for _ in 0..3 {
        app.tick_git_write();
        assert!(app.git_write.form.is_none());
    }
    press(&mut app, KeyCode::Esc);
    wait_for(&mut app, "the form", |a| a.git_write.form.is_some());
    // it counts as a window: nothing else opens over it
    assert!(!app.calm());
    press(&mut app, KeyCode::F(10));
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_none() && app.dialog.is_none());
    assert!(app.git_write.form.is_some());
}

/// The pane is all of a screen this narrow. In it Hangul is no command, and
/// is told; in the form it is text, also a letter that is not whole.
#[test]
fn on_a_narrow_screen_hangul_is_told_in_the_pane_and_is_text_in_the_form() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    screen(&mut app, 60, 20);
    press(&mut app, KeyCode::Char('ㅊ'));
    assert!(app.hangul_notice.is_some());
    assert!(!app.git_write.running() && app.git_write.form.is_none());
    app.hangul_notice = None;
    form(&mut app);
    for c in "ㅊ커밋".chars() {
        press(&mut app, KeyCode::Char(c));
        assert!(app.hangul_notice.is_none(), "{c}");
    }
    let shown = screen(&mut app, 60, 20);
    assert!(
        shown.contains("ㅊ커밋") && shown.contains("[ 커밋 ]"),
        "{shown}"
    );
}

/// `c`, a title, and the button; git is not waited for.
fn commit_now(app: &mut App) {
    press(app, KeyCode::Char('c'));
    commit_now_after(app);
}

/// The same when `c` was pressed.
fn commit_now_after(app: &mut App) {
    wait_for(app, "the form", |a| a.git_write.form.is_some());
    typed(app, "mine");
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    super::git_pane::later(app);
    press(app, KeyCode::Enter);
    assert!(app.git_write.running());
}

#[test]
fn quitting_tells_whether_the_commit_was_made() {
    let quit = |app: &mut App| {
        let mut said = Vec::new();
        let end = Instant::now() + Duration::from_secs(60);
        let ok = app.quit_git_write(end, &mut said);
        (ok, String::from_utf8(said).unwrap())
    };
    // stopped or done, as it happens: what is told is what is so
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    commit_now(&mut app);
    let (_, said) = quit(&mut app);
    let made = subjects(tmp.path()) != "one\n";
    assert_eq!(said.contains("커밋하지 않음"), !made, "{said}");
    assert!(!said.is_empty());

    // it changed since the form opened: this one never comes to git
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    git(tmp.path(), &["reset", "-q"]);
    typed(&mut app, "mine");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    let (ok, said) = quit(&mut app);
    assert!(!ok && said.contains("커밋하지 않음"), "{said}");

    // nothing was to be committed yet
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    press(&mut app, KeyCode::Char('c'));
    assert_eq!(quit(&mut app), (true, String::new()));
}

/// One that gives no answer at all, whatever it is asked.
#[test]
fn quitting_without_an_answer_says_that_there_may_be_a_commit() {
    use crate::git_commit::{Commit, Seen};
    use crate::git_do::{End, Job};
    let (tmp, mut app) = fixture();
    let seen = Seen {
        branch: None,
        head: None,
        staged: Vec::new(),
        author: None,
        key: None,
    };
    let draft = Default::default();
    for (commit, told) in [
        (
            Some(Commit {
                seen,
                draft,
                place: Default::default(),
            }),
            true,
        ),
        (None, false),
    ] {
        let (free, held) = std::sync::mpsc::channel::<()>();
        let work = move |_: &Order, _: &crate::git_do::Progress| {
            let _ = held.recv();
            End::Stopped { lock: None }
        };
        let top = tmp.path().to_path_buf();
        let job = Job::start(Order::commit(commit), top, Instant::now(), work);
        app.git_write.job = Some(job);
        let mut said = Vec::new();
        let ok = app.quit_git_write(Instant::now(), &mut said);
        drop(free);
        let said = String::from_utf8(said).unwrap();
        assert_eq!(ok, !told, "{said}");
        assert_eq!(said.contains("커밋이 생겼을 수"), told, "{said}");
        assert_eq!(said.is_empty(), !told, "{said}");
    }
}

/// git's own `error:` line, where no hook or setting runs anything.
#[cfg(unix)]
#[test]
fn what_git_says_of_a_commit_that_failed_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    let conf = tempfile::tempdir().unwrap();
    app.config_dir = Some(conf.path().to_path_buf());
    let objects = tmp.path().join(".git/objects");
    let mut all = vec![objects.clone()];
    // (not the lock that git's maintenance after a commit holds for a moment)
    let inside = (std::fs::read_dir(&objects).unwrap()).map(|e| e.unwrap().path());
    all.extend(inside.filter(|p| p.is_dir()));
    let set = |mode| {
        for dir in &all {
            std::fs::set_permissions(dir, PermissionsExt::from_mode(mode)).unwrap();
        }
    };
    set(0o555);
    // (root may write all the same)
    let root = std::fs::write(objects.join("x"), "").is_ok();
    if !root {
        commit_now(&mut app);
        wait_for(&mut app, "git", |a| !a.git_write.running());
    }
    set(0o755);
    if root {
        return;
    }
    assert!(app.flush_failure_log(Duration::from_secs(60)));
    let kept = crate::failure_log::folder(conf.path()).join("failures.jsonl");
    let kept = std::fs::read_to_string(kept).unwrap();
    assert!(NO_OBJECTS.iter().any(|s| kept.contains(s)), "{kept}");
    // (what was typed is not)
    assert!(!kept.contains("mine"), "{kept}");
}

#[test]
fn a_commit_that_is_not_what_the_form_showed_is_told_so() {
    use crate::git_commit::{Commit, Made, Seen};
    let seen = Seen {
        branch: Some("main".into()),
        head: None,
        staged: Vec::new(),
        author: None,
        key: None,
    };
    let draft = Default::default();
    let order = Order::commit(Some(Commit {
        seen,
        draft,
        place: Default::default(),
    }));
    let mut made = Made {
        hash: Some("abcdef0".into()),
        files: Some(5),
        more: ["a", "b", "c", "d", "e"].map(String::from).into(),
        branch: Some("other".into()),
        clean: true,
        ours: true,
        lock: None,
    };
    let tell = |made: &Made| crate::app::git_write_glue::committed(made, &order);
    let said = tell(&made);
    assert!(said.starts_with("커밋함: abcdef0"), "{said}");
    assert!(said.contains("폼에서는 0개") && said.contains("브랜치는 other"));
    assert!(said.contains("폼에 없던 파일: a, b, c 외 2개"), "{said}");
    made.clean = false;
    assert!(tell(&made).contains("정상으로 끝나지 않음"));
    made.hash = None;
    assert!(tell(&made).contains("알 수 없음"));
}

/// Reading for the form changes nothing: it is no reason not to quit, and a
/// commit is one.
#[test]
fn reading_for_the_form_holds_up_nobody_who_quits() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    press(&mut app, KeyCode::Char('c'));
    // (what the pane says instead, when it takes no commit now)
    let said = (app.status.clone(), screen(&mut app, 80, 24));
    assert!(app.git_write.running(), "{said:?}");
    assert!(!app.git_write.writes(), "{said:?}");
    assert!(app.blockers().is_empty() && app.cut_short_lines().is_empty());
    commit_now_after(&mut app);
    assert_eq!(app.blockers().len(), 1);
    assert_eq!(app.cut_short_lines().len(), 1);
}

/// The form with a title typed, and the button for the editor pressed.
fn in_the_editor(app: &mut App, editor: crate::editor::EditorRunner) {
    app.editor_vars = (None, Some("ed --wait".into()));
    app.editor_runner = editor;
    super::git_pane::later(app);
    if app.git_write.form.as_ref().unwrap().form.field() != crate::git_forms::Field::Editor {
        for _ in 0..3 {
            press(app, KeyCode::Tab);
        }
        super::git_pane::later(app);
    }
    press(app, KeyCode::Enter);
    assert!(app.has_pending_edit());
    app.run_edit(|f| Ok(f()));
    assert!(!app.has_pending_edit());
}

fn text_of(app: &App) -> (String, String) {
    let draft = app.git_write.form.as_ref().unwrap().form.draft();
    (draft.title, draft.body)
}

#[test]
fn the_text_goes_to_the_editor_and_what_it_saved_comes_back() {
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    typed(&mut app, "제목");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    in_the_editor(
        &mut app,
        Arc::new(move |argv| {
            let file = PathBuf::from(argv.last().unwrap());
            let text = std::fs::read_to_string(&file).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode(&file), 0o600);
                assert_eq!(mode(file.parent().unwrap()), 0o700);
            }
            std::fs::write(&file, "새 제목\r\n\r\n본문\r\n").unwrap();
            // (as an editor leaves it)
            std::fs::write(file.with_extension("swp"), "x").unwrap();
            kept.lock().unwrap().push((argv.to_vec(), file, text));
            Ok(())
        }),
    );
    assert_eq!(text_of(&app), ("새 제목".into(), "본문".into()));
    let (argv, file, text) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(argv[..2], ["ed", "--wait"]);
    assert_eq!(text, "제목\n");
    assert!(!file.parent().unwrap().exists());
    // Esc keeps it, and it is what is committed
    press(&mut app, KeyCode::Esc);
    commit_now(&mut app);
    done(&mut app);
    assert_eq!(subjects(tmp.path()), "새 제목mine\none\n");
}

#[test]
fn an_editor_that_failed_or_saved_no_text_changes_nothing() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    typed(&mut app, "t");
    let saves = |bytes: &'static [u8], end: Result<(), String>| {
        let run = move |argv: &[OsString]| {
            std::fs::write(argv.last().unwrap(), bytes).unwrap();
            end.clone()
        };
        Arc::new(run) as crate::editor::EditorRunner
    };
    for (bytes, end, told) in [
        (&b"other"[..], Err("code 1".into()), "code 1"),
        (&b"\xff\xfe"[..], Ok(()), "UTF-8"),
        (&b"t\n"[..], Err("code 2".into()), "code 2"),
        (&b"t\n"[..], Ok(()), "--wait"),
    ] {
        in_the_editor(&mut app, saves(bytes, end));
        assert_eq!(text_of(&app), ("t".into(), String::new()), "{told}");
        let error = app.git_write.form.as_ref().unwrap().form.error.clone();
        let error = error.unwrap();
        assert!(error.contains(told), "{error}");
        // what was written and not taken is still there
        let kept = kept_folder(&mut app);
        assert_eq!(kept.is_some(), bytes != b"t\n", "{error}");
        if let Some(folder) = kept {
            let file = folder.join("COMMIT_EDITMSG");
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
            std::fs::remove_dir_all(folder).unwrap();
        }
    }
    // killed: only the file beside it has the text
    let killed = |argv: &[OsString]| {
        std::fs::write(Path::new(argv.last().unwrap()).with_extension("swp"), "x").unwrap();
        Err("killed".into())
    };
    in_the_editor(&mut app, Arc::new(killed));
    let folder = kept_folder(&mut app).unwrap();
    assert!(folder.join("COMMIT_EDITMSG.swp").exists());
    std::fs::remove_dir_all(folder).unwrap();
}

/// Where no rules are kept (FAT) the text is edited all the same, and it is
/// said that others may read it.
#[cfg(windows)]
#[test]
fn a_commit_text_that_is_open_to_others_is_told_of() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    let writes = |argv: &[OsString]| {
        std::fs::write(argv.last().unwrap(), "t\n").unwrap();
        Ok(())
    };
    for open in [true, false] {
        crate::temp_copy::NO_RULES.set(open);
        in_the_editor(&mut app, Arc::new(writes));
        crate::temp_copy::NO_RULES.set(false);
        assert_eq!(text_of(&app).0, "t");
        let error = app.git_write.form.as_ref().unwrap().form.error.clone();
        let told = error.is_some_and(|e| e.contains(crate::temp_copy::open_msg()));
        assert_eq!(told, open);
    }
}

/// A link in the place of the text is not followed: it could name any file.
#[cfg(unix)]
#[test]
fn a_link_that_an_editor_left_is_not_read() {
    let Some((tmp, mut app)) = to_commit() else {
        return;
    };
    // (the same text as was given: not even then)
    for text in ["secret", "t\n"] {
        let other = tmp.path().join("other");
        std::fs::write(&other, text).unwrap();
        form(&mut app);
        if text == "secret" {
            typed(&mut app, "t");
        }
        let end = match text {
            "secret" => Ok(()),
            _ => Err("code 1".to_string()),
        };
        let swaps = move |argv: &[OsString]| {
            let file = argv.last().unwrap();
            std::fs::remove_file(file).unwrap();
            std::os::unix::fs::symlink(&other, file).unwrap();
            end.clone()
        };
        in_the_editor(&mut app, Arc::new(swaps));
        assert_eq!(text_of(&app), ("t".into(), String::new()));
        let folder = kept_folder(&mut app).unwrap();
        assert!(folder.join("COMMIT_EDITMSG").is_symlink());
        std::fs::remove_dir_all(folder).unwrap();
        press(&mut app, KeyCode::Esc);
    }
}

/// The folder that the box names, which is closed.
fn kept_folder(app: &mut App) -> Option<PathBuf> {
    let (boxes, _) = app.fail_box.take();
    let kept = boxes.iter().find(|f| f.title.contains("남겨"))?;
    Some(PathBuf::from(&kept.details[0]))
}

/// The window has no terminal to give; its box is one.
#[test]
fn the_editor_of_the_text_has_the_windows_box() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    app.log_in_without_a_terminal();
    form(&mut app);
    typed(&mut app, "제목");
    app.editor_vars = (None, Some("ed --wait".into()));
    let seen = super::shell_tests::Seen::new();
    let (given, file) = (Arc::clone(&seen), Arc::new(std::sync::Mutex::new(None)));
    let kept = Arc::clone(&file);
    app.shell_start = Arc::new(move |start| {
        *kept.lock().unwrap() = start.argv.last().map(PathBuf::from);
        let pty = super::shell_tests::Fake(Arc::clone(&given));
        Ok(Box::new(pty) as Box<dyn crate::shellpane::pty::Pty>)
    });
    super::git_pane::later(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Tab);
    }
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.work_in_a_box());
    super::shell_tests::until(&mut app, |a| a.box_takes_text());
    let file = file.lock().unwrap().clone().unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "제목");
    std::fs::write(&file, "other\n\ntext\n").unwrap();
    seen.exits(0);
    super::shell_tests::until(&mut app, |a| !a.box_is_open());
    assert_eq!(text_of(&app), ("other".into(), "text".into()));
    assert!(!file.exists());
}

/// Sign with a script in the place of gpg, which the settings of the
/// repository name.
fn signs(dir: &Path, script: &str) {
    write(
        dir,
        ".git/sign.sh",
        &format!("#!/bin/sh\ncat > /dev/null\n{script}\n"),
    );
    may_run(&dir.join(".git/sign.sh"));
    let program = dir.join(".git/sign.sh");
    let program = program.to_str().unwrap().replace('\\', "/");
    git(dir, &["config", "gpg.program", &program]);
    git(dir, &["config", "commit.gpgsign", "true"]);
}

/// [`to_commit`] where commits are signed. The settings are there before the
/// pane opens, which asks about them. The other folder is hdir's own.
fn to_sign(script: &str) -> Option<(TempDir, TempDir, App)> {
    let (tmp, _) = to_commit()?;
    signs(tmp.path(), script);
    let conf = tempfile::tempdir().unwrap();
    let mut app = app_at(tmp.path());
    app.config_dir = Some(conf.path().to_path_buf());
    app.git_writer = Some(Arc::new(Writer::alone(Duration::from_secs(3600))));
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    assert!(app.git.as_ref().unwrap().asks());
    press(&mut app, KeyCode::Enter);
    yes(&mut app);
    done(&mut app);
    Some((tmp, conf, app))
}

const SIGNS: &str = "printf '\\n[GNUPG:] SIG_CREATED x\\n' >&2; echo fake-signature";

#[test]
fn a_signed_commit_is_made_in_the_terminal_after_the_question() {
    let Some((tmp, _conf, mut app)) = to_sign(SIGNS) else {
        return;
    };
    form(&mut app);
    assert!(screen(&mut app, 80, 24).contains("서명: 켬"));
    commit_now_after(&mut app);
    done(&mut app);
    assert!(!app.has_pending_monitor(), "asked first");
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    assert!(app.signs_in_terminal());
    assert_eq!(subjects(tmp.path()), "one\n");
    app.run_monitor(|f| Ok(f()));
    assert!(!app.has_pending_monitor());
    assert!(says(&app).contains("커밋함: "), "{}", says(&app));
    assert_eq!(subjects(tmp.path()), "mine\none\n");
    assert!(is_signed(tmp.path()));
    form_is_empty_after(&mut app);
}

/// The text of a commit that was made is gone.
fn form_is_empty_after(app: &mut App) {
    done(app);
    assert!(!says(app).contains("쓴 글"), "{}", says(app));
}

/// A hook that came since is asked about, and git gets the terminal again,
/// not the screen of hdir.
#[test]
fn what_changed_before_the_terminal_is_asked_about_after_it() {
    let Some((tmp, _conf, mut app)) = to_sign(SIGNS) else {
        return;
    };
    commit_now(&mut app);
    done(&mut app);
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    let hook = ".git/hooks/pre-commit";
    write(tmp.path(), hook, "#!/bin/sh\nexit 0\n");
    may_run(&tmp.path().join(hook));
    app.run_monitor(|f| Ok(f()));
    wait_for(&mut app, "the question", |a| a.dialog.is_some());
    assert_eq!(subjects(tmp.path()), "one\n");
    yes(&mut app);
    wait_for(&mut app, "the terminal again", |a| a.has_pending_monitor());
    assert_eq!(subjects(tmp.path()), "one\n");
    app.run_monitor(|f| Ok(f()));
    assert_eq!(subjects(tmp.path()), "mine\none\n", "{}", says(&app));
}

struct NoKey(std::sync::atomic::AtomicUsize);
impl crate::launcher::Launcher for NoKey {
    fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        panic!("git is not run by this");
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        panic!("nor this");
    }
    fn wait_key(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_signature_that_fails_keeps_the_text_and_waits_for_a_key() {
    let Some((tmp, conf, mut app)) = to_sign("echo 'TOKEN=abc' >&2; exit 2") else {
        return;
    };
    let keys = Arc::new(NoKey(Default::default()));
    app.launcher = keys.clone();
    commit_now(&mut app);
    done(&mut app);
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    app.run_monitor(|f| Ok(f()));
    assert_eq!(keys.0.load(Ordering::SeqCst), 1);
    assert!(says(&app).contains("종료 코드 128"), "{}", says(&app));
    assert!(says(&app).contains("쓴 글은 c에"), "{}", says(&app));
    assert_eq!(subjects(tmp.path()), "one\n");
    assert!(app.flush_failure_log(Duration::from_secs(60)));
    let kept = crate::failure_log::folder(conf.path()).join("failures.jsonl");
    let kept = std::fs::read_to_string(kept).unwrap();
    assert!(!kept.contains("TOKEN") && !kept.contains("mine"), "{kept}");
}

/// Ctrl+C while all was looked at again: git is not started. What was typed
/// till then is dropped, and hdir says what came of it when it has to end.
#[test]
fn an_interrupt_before_git_has_the_terminal_makes_no_commit() {
    let Some((tmp, _conf, mut app)) = to_sign(SIGNS) else {
        return;
    };
    app.launcher = Arc::new(NoKey(Default::default()));
    commit_now(&mut app);
    done(&mut app);
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&dropped);
    app.discard_input = Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    app.interrupted = || true;
    app.run_monitor(|f| Ok(f()));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(subjects(tmp.path()), "one\n");
    let err = said_at_the_end(&mut app);
    assert_eq!(err.matches("커밋하지 않음").count(), 1, "{err}");
    // (hdir ends: nothing has it any more)
    assert!(!err.contains("남아 있음"), "{err}");
}

/// hdir ends before a question that came of it is there to be seen.
#[test]
fn a_question_that_nobody_sees_any_more_is_told_as_no_commit() {
    let Some((tmp, _conf, mut app)) = to_sign(SIGNS) else {
        return;
    };
    commit_now(&mut app);
    done(&mut app);
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    let hook = ".git/hooks/pre-commit";
    write(tmp.path(), hook, "#!/bin/sh\nexit 0\n");
    may_run(&tmp.path().join(hook));
    app.run_monitor(|f| Ok(f()));
    let err = said_at_the_end(&mut app);
    assert_eq!(err.matches("커밋하지 않음").count(), 1, "{err}");
    assert_eq!(subjects(tmp.path()), "one\n");
}

/// Nothing else is staged between the last question and the terminal, and
/// who quits then is told that there is no commit.
#[test]
fn a_commit_that_waits_for_the_terminal_holds_up_the_next_git() {
    let Some((tmp, _conf, mut app)) = to_sign(SIGNS) else {
        return;
    };
    commit_now(&mut app);
    done(&mut app);
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    let before = short(tmp.path());
    press(&mut app, KeyCode::Char('a'));
    assert!(app.git_write.job.is_none());
    assert_eq!(short(tmp.path()), before);
    let err = said_at_the_end(&mut app);
    assert_eq!(err.matches("커밋하지 않음").count(), 1, "{err}");
    assert_eq!(subjects(tmp.path()), "one\n");
}

/// What hdir writes when it ends now, all the way it goes then.
fn said_at_the_end(app: &mut App) -> String {
    app.terminate();
    let mut err = Vec::new();
    assert!(!app.quit_jobs(Duration::from_secs(60), &mut err));
    String::from_utf8(err).unwrap()
}

/// What does not start is dropped; the text is not.
#[test]
fn a_signed_commit_and_an_editor_that_are_dropped_keep_the_text() {
    let Some((_tmp, _conf, mut app)) = to_sign(SIGNS) else {
        return;
    };
    commit_now(&mut app);
    done(&mut app);
    yes(&mut app);
    wait_for(&mut app, "the terminal", |a| a.has_pending_monitor());
    app.shell_start = Arc::new(|_| Err("no such program".into()));
    assert!(app.work_in_a_box());
    super::shell_tests::until(&mut app, |a| !a.box_is_open());
    assert!(!app.has_pending_monitor() && !app.git_write.running());
    let (boxes, _) = app.fail_box.take();
    let told = format!("{} {boxes:?}", says(&app));
    assert!(told.contains("no such program"), "{told}");
    done(&mut app);
    form(&mut app);
    assert_eq!(text_of(&app).0, "mine");
    super::git_pane::later(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Tab);
    }
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    let folder = app.git_write.editing.as_ref().unwrap().path().to_path_buf();
    assert!(app.work_in_a_box());
    super::shell_tests::until(&mut app, |a| !a.box_is_open());
    assert!(!app.has_pending_edit() && !folder.exists());
    assert_eq!(text_of(&app).0, "mine");
}

/// The window: who signs asks in the box, on the terminal it is told of.
#[cfg(unix)]
#[test]
fn a_signer_asks_in_the_box_of_the_window() {
    use super::box_tests::{box_shows, hit, starts_git, types};
    let script = format!(
        "[ -c \"$GPG_TTY\" ] || exit 9; printf 'Pass''phrase: ' > \"$GPG_TTY\"; \
         read x < \"$GPG_TTY\"; [ \"$x\" = open ] || exit 8; {SIGNS}"
    );
    for (word, subjects_then) in [("open", "mine\none\n"), ("wrong", "one\n")] {
        let Some((tmp, _conf, mut app)) = to_sign(&script) else {
            return;
        };
        app.log_in_without_a_terminal();
        starts_git(&mut app);
        commit_now(&mut app);
        done(&mut app);
        yes(&mut app);
        wait_for(&mut app, "the box's turn", |a| a.has_pending_monitor());
        assert!(app.work_in_a_box());
        box_shows(&mut app, "Passphrase:");
        box_shows(&mut app, "git: 커밋");
        types(&mut app, word);
        hit(&mut app, KeyCode::Enter);
        if word == "wrong" {
            super::shell_tests::until(&mut app, |a| a.box_waits_for_a_key());
            screen(&mut app, 80, 24);
            hit(&mut app, KeyCode::Enter);
        }
        super::shell_tests::until(&mut app, |a| !a.box_is_open());
        assert_eq!(subjects(tmp.path()), subjects_then, "{}", says(&app));
        if word == "open" {
            assert!(says(&app).contains("커밋함: "), "{}", says(&app));
            assert!(is_signed(tmp.path()));
        } else {
            assert_eq!(app.fail_box.take().0.len(), 1);
            done(&mut app);
            form(&mut app);
            assert_eq!(text_of(&app).0, "mine", "the text is kept");
        }
    }
}

fn is_signed(dir: &Path) -> bool {
    let mut cmd = std::process::Command::new("git");
    cmd.envs(alone()).arg("-C").arg(dir);
    let out = cmd.args(["cat-file", "commit", "HEAD"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains("\ngpgsig fake-signature")
}

/// `a` is `1` on `main`, `2` on `other`, which has `there/b` too.
fn two_branches() -> Option<TempDir> {
    let tmp = repo()?;
    let d = tmp.path();
    write(d, "a", "1\n");
    commit_all(d, "one");
    git(d, &["switch", "-q", "-c", "other"]);
    write(d, "a", "22\n");
    write(d, "there/b", "1\n");
    write(d, "there/deep/c", "1\n");
    commit_all(d, "two");
    git(d, &["switch", "-q", "main"]);
    Some(tmp)
}

fn branches(app: &mut App) {
    press(app, KeyCode::Char('b'));
    loaded(app);
}

fn on(dir: &Path) -> String {
    let head = std::fs::read_to_string(dir.join(".git/HEAD")).unwrap();
    head.trim().trim_start_matches("ref: refs/heads/").into()
}

#[test]
fn w_switches_to_the_branch_and_the_panel_shows_its_files() {
    let Some(tmp) = two_branches() else { return };
    let d = tmp.path();
    let mut app = open(d);
    // only in their own list
    press(&mut app, KeyCode::Char('u'));
    assert!(says(&app).contains("브랜치 목록"), "{}", says(&app));
    branches(&mut app);
    stand_on(&mut app, "main · ");
    press(&mut app, KeyCode::Char('u'));
    assert!(says(&app).contains("이미"), "{}", says(&app));
    // (the window covers the panels)
    let shows_there = |a: &App| a.panels[0].entries.iter().any(|e| e.name == "there");
    assert!(!shows_there(&app));
    stand_on(&mut app, "other · ");
    // Hangul is told of, and does nothing
    press(&mut app, KeyCode::Char('ㅕ'));
    assert!(app.hangul_notice.is_some() && !app.git_write.running());
    super::git_pane::later(&mut app);
    hit(&mut app, 'u');
    assert_eq!(says(&app), "전환함: other");
    assert_eq!(on(d), "other");
    wait_for(&mut app, "the panel", |a| shows_there(a));
    // a panel in a folder that the other branch does not have
    app.panels[0].cwd = d.join("there/deep");
    stand_on(&mut app, "main · ");
    hit(&mut app, 'u');
    assert_eq!(on(d), "main");
    let top = d.to_path_buf();
    wait_for(&mut app, "the folder above", |a| a.panels[0].cwd == top);
}

#[test]
fn changes_that_would_be_overwritten_are_named() {
    let Some(tmp) = two_branches() else { return };
    let d = tmp.path();
    write(d, "a", "mine\n");
    let mut app = open(d);
    branches(&mut app);
    stand_on(&mut app, "other · ");
    press(&mut app, KeyCode::Char('u'));
    wait_for(&mut app, "the box", |a| a.fail_box_visible());
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("전환하지 못함"), "{shown}");
    assert!(shown.contains("stash 목록(s)"), "{shown}");
    assert!(shown.contains("직접 옮기거나"), "{shown}");
    assert_eq!(on(d), "main");
}

#[test]
fn a_in_the_branches_asks_for_the_name_of_a_new_one() {
    let Some(tmp) = two_branches() else { return };
    let d = tmp.path();
    let mut app = open(d);
    branches(&mut app);
    press(&mut app, KeyCode::Char('a'));
    for w in [120, 60, 40] {
        let shown = screen(&mut app, w, 24);
        assert!(shown.contains("main에서 시작"), "{shown}");
    }
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_eq!(on(d), "main");
    press(&mut app, KeyCode::F(7));
    super::git_pane::later(&mut app);
    typed(&mut app, "기능/w");
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert_eq!(says(&app), "새 브랜치로 전환함: 기능/w");
    assert_eq!(on(d), "기능/w");
    // a name git does not take is told
    press(&mut app, KeyCode::Char('a'));
    super::git_pane::later(&mut app);
    typed(&mut app, "a b");
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert!(says(&app).contains("a b"), "{}", says(&app));
    assert_eq!(on(d), "기능/w");
}

#[test]
fn hooks_of_the_other_branch_are_asked_about_with_its_commit() {
    let Some(tmp) = two_branches() else { return };
    let d = tmp.path();
    git(d, &["config", "core.hooksPath", "there"]);
    let mut app = open(d);
    branches(&mut app);
    stand_on(&mut app, "other · ");
    hit(&mut app, 'u');
    let shown = screen(&mut app, 80, 30);
    assert!(shown.contains("훅 폴더를 저장소가 정했거나"), "{shown}");
    assert!(shown.contains("훅 폴더에 있는 파일 1개"), "{shown}");
    // a dialog like any other: no other question opens over it
    assert!(!app.calm());
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none(), "Cancel comes first");
    assert_eq!(on(d), "main");
    hit(&mut app, 'u');
    yes(&mut app);
    done(&mut app);
    // (one question, not for ever)
    assert!(app.dialog.is_none());
    assert_eq!(on(d), "other");
}

#[test]
fn the_hint_and_the_menu_have_the_branch_keys() {
    let Some(tmp) = two_branches() else { return };
    let mut app = open(tmp.path());
    branches(&mut app);
    shows(&mut app, 160, 24, "u 전환 · a 새 브랜치");
    shows(&mut app, 40, 24, "u 전환");
    stand_on(&mut app, "other · ");
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('u'));
    done(&mut app);
    assert_eq!(on(tmp.path()), "other");
}

fn stashes(app: &mut App) {
    press(app, KeyCode::Char('s'));
    loaded(app);
}

fn stashed(dir: &Path) -> usize {
    let mut cmd = std::process::Command::new("git");
    cmd.envs(alone()).arg("-C").arg(dir).args(["stash", "list"]);
    let out = cmd.output().unwrap().stdout;
    String::from_utf8(out).unwrap().lines().count()
}

#[test]
fn changes_are_stashed_taken_out_and_dropped() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    write(d, "new", "1\n");
    let mut app = open(d);
    stashes(&mut app);
    shows(&mut app, 40, 24, "u 꺼내기");
    // Hangul is told of, and does nothing
    for key in ['ㅁ', 'ㅇ', 'ㅕ'] {
        press(&mut app, KeyCode::Char(key));
        assert!(app.hangul_notice.is_some(), "{key}");
        assert!(app.dialog.is_none() && !app.git_write.running(), "{key}");
        app.hangul_notice = None;
        super::git_pane::later(&mut app);
    }
    press(&mut app, KeyCode::Char('a'));
    super::git_pane::later(&mut app);
    typed(&mut app, "한글 w");
    press(&mut app, KeyCode::Enter);
    // there is an untracked file: that one too?
    for w in [120, 80, 40] {
        let shown = screen(&mut app, w, 24);
        assert!(shown.contains("추적 안 하는"), "{shown}");
    }
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    done(&mut app);
    assert_eq!(says(&app), "stash에 넣음: 한글 w");
    assert_eq!(short(d), ["?? new"]);
    assert_eq!(stashed(d), 1);
    stand_on(&mut app, "한글 w");
    hit(&mut app, 'u');
    assert!(says(&app).contains("꺼냄"), "{}", says(&app));
    assert_eq!((short(d).len(), stashed(d)), (4, 0));
    // dropping one asks, and Cancel comes first
    git(d, &["stash", "push", "-q", "-m", "old"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    // (while a filter is typed the key only ends that)
    for key in [KeyCode::F(8), KeyCode::Delete] {
        stand_on(&mut app, "old");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, key);
        assert!(app.dialog.is_none(), "{key}");
        press(&mut app, KeyCode::Esc);
        assert!(app.git.is_some(), "{key}");
    }
    for key in [KeyCode::Char('d'), KeyCode::F(8), KeyCode::Delete] {
        stand_on(&mut app, "old");
        press(&mut app, key);
        shows(&mut app, 80, 24, "버릴까요");
        shows(&mut app, 40, 24, "버릴까요");
        super::git_pane::later(&mut app);
        press(&mut app, KeyCode::Enter);
        assert_eq!(stashed(d), 1);
    }
    press(&mut app, KeyCode::Char('d'));
    yes(&mut app);
    done(&mut app);
    assert!(says(&app).contains("git stash apply"), "{}", says(&app));
    assert_eq!(stashed(d), 0);
}

#[test]
fn a_conflict_shows_the_changes_and_keeps_the_stash() {
    let Some(tmp) = two_branches() else { return };
    let d = tmp.path();
    write(d, "a", "mine\n");
    git(d, &["stash", "push", "-q", "-m", "x"]);
    git(d, &["switch", "-q", "other"]);
    let mut app = open(d);
    stashes(&mut app);
    shows(&mut app, 160, 24, "u 꺼내기 · a 넣기 · d 버리기");
    stand_on(&mut app, "stash@{0}");
    hit(&mut app, 'u');
    assert!(says(&app).contains("충돌 1개"), "{}", says(&app));
    assert_eq!(stashed(d), 1);
    shows(&mut app, 120, 24, "충돌 (1)");
}

/// The other branch has a file where the panel's folder was.
#[test]
fn a_panel_leaves_a_folder_that_is_a_file_on_the_other_branch() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    write(d, "sub/x/b", "1\n");
    commit_all(d, "one");
    git(d, &["switch", "-q", "-c", "other"]);
    std::fs::remove_dir_all(d.join("sub")).unwrap();
    write(d, "sub", "1\n");
    commit_all(d, "two");
    for folder in ["sub", "sub/x"] {
        git(d, &["switch", "-q", "main"]);
        let mut app = open(d);
        app.panels[0].cwd = d.join(folder);
        branches(&mut app);
        stand_on(&mut app, "other · ");
        hit(&mut app, 'u');
        assert_eq!(on(d), "other");
        let top = d.to_path_buf();
        wait_for(&mut app, "the folder above", |a| a.panels[0].cwd == top);
    }
}

/// Esc that came in one batch with the key of the button.
#[test]
fn a_form_that_closes_before_its_editor_starts_takes_it_along() {
    let Some((_tmp, mut app)) = to_commit() else {
        return;
    };
    form(&mut app);
    typed(&mut app, "one");
    app.editor_vars = (None, Some("ed --wait".into()));
    super::git_pane::later(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Tab);
    }
    super::git_pane::later(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.has_pending_edit());
    press(&mut app, KeyCode::Esc);
    assert!(app.git_write.form.is_none());
    assert!(!app.has_pending_edit() && app.git_write.editing.is_none());
    form(&mut app);
    assert_eq!(text_of(&app).0, "one", "the text is kept");
}

/// The job list opens over git's work, and closes when that has a question.
fn kept_waiting(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
    assert!(app.job_list.is_some());
    wait_for(app, "git", |a| !a.git_write.running());
    app.tick();
    assert!(app.dialog.is_none());
    super::git_pane::later(app);
    press(app, KeyCode::Esc);
    assert!(app.job_list.is_none());
}

/// The same for both ways of a stash.
#[test]
fn a_question_about_a_stash_that_had_to_wait_is_dropped_and_told() {
    for take in [false, true] {
        let Some(tmp) = three() else { return };
        let d = tmp.path();
        write(d, "there/b", "1\n");
        commit_all(d, "hooks");
        write(d, "a", "333\n");
        if take {
            git(d, &["stash", "push", "-q", "-m", "old"]);
        }
        git(d, &["config", "core.hooksPath", "there"]);
        let before = (short(d), stashed(d));
        let mut app = open(d);
        stashes(&mut app);
        let start = |app: &mut App| {
            if take {
                stand_on(app, "old");
                press(app, KeyCode::Char('u'));
            } else {
                press(app, KeyCode::Char('a'));
                super::git_pane::later(app);
                typed(app, "x");
                press(app, KeyCode::Enter);
            }
        };
        start(&mut app);
        kept_waiting(&mut app);
        wait_for(&mut app, "the line", |a| says(a).contains("stash하지 않음"));
        assert!(app.dialog.is_none());
        // and not later either
        app.tick();
        assert!(app.dialog.is_none());
        assert_eq!((short(d), stashed(d)), before, "take: {take}");
        // with no window between it asks
        super::git_pane::later(&mut app);
        start(&mut app);
        done(&mut app);
        assert!(app.dialog.is_some(), "take: {take}");
    }
}

/// Asked minutes later, nobody would know what a question is about.
#[test]
fn a_question_that_another_window_kept_waiting_is_dropped_and_told() {
    let Some(tmp) = two_branches() else { return };
    let d = tmp.path();
    git(d, &["config", "core.hooksPath", "there"]);
    let mut app = open(d);
    branches(&mut app);
    stand_on(&mut app, "other · ");
    press(&mut app, KeyCode::Char('u'));
    kept_waiting(&mut app);
    wait_for(&mut app, "the line", |a| says(a).contains("전환하지 않음"));
    assert!(app.dialog.is_none());
    assert_eq!(on(d), "main");
    // with no window between it asks
    hit(&mut app, 'u');
    assert!(app.dialog.is_some());
}

#[test]
fn d_asks_and_puts_the_change_in_the_trash() {
    let Some(tmp) = three() else { return };
    let d = tmp.path();
    write(d, "new/k", "1\n");
    write(d, ".git/info/exclude", ".env\n");
    write(d, "new/.env", "1\n");
    let mut app = open(d);
    let trash = Arc::new(crate::trash::fake::FakeTrash::new());
    app.trash = Arc::clone(&trash) as _;
    // Hangul is told of, and does nothing
    stand_on(&mut app, "a · 바뀜");
    press(&mut app, KeyCode::Char('ㅇ'));
    assert!(app.hangul_notice.is_some() && !app.git_write.running());
    app.hangul_notice = None;
    super::git_pane::later(&mut app);
    for key in [KeyCode::Char('d'), KeyCode::F(8), KeyCode::Delete] {
        press(&mut app, key);
        done(&mut app);
        for (w, h) in [(40, 24), (80, 24), (120, 24), (40, 14)] {
            shows(&mut app, w, h, "버릴까요");
        }
        super::git_pane::later(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none(), "Cancel comes first");
        assert_eq!(short(d).len(), 4);
    }
    hit(&mut app, 'd');
    yes(&mut app);
    done(&mut app);
    assert!(says(&app).contains("버림: 1개"), "{}", says(&app));
    assert_eq!(short(d), [" M b", " M c", "?? new/"]);
    assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "1\n");
    // on to the next file, as after `t`
    shows(&mut app, 120, 24, "b · 바뀜");
    // a folder: what git ignores in it is named
    stand_on(&mut app, "new · 추적 안 함");
    hit(&mut app, 'd');
    let shown = screen(&mut app, 80, 24);
    assert!(
        shown.contains("무시하는 파일 1개를 버릴까요") && shown.contains("new/.env"),
        "{shown}"
    );
    yes(&mut app);
    done(&mut app);
    assert!(!d.join("new").exists());
    assert_eq!(trash.trashed.lock().unwrap().len(), 2);
    // what is staged is not
    git(d, &["add", "b"]);
    press(&mut app, KeyCode::Char('r'));
    loaded(&mut app);
    stand_on(&mut app, "b · stage됨");
    press(&mut app, KeyCode::Char('d'));
    assert!(says(&app).contains("먼저 t"), "{}", says(&app));
}

/// A trash that waits, as for the Finder, until it is cancelled.
struct Silent(crate::trash::fake::FakeTrash);

impl crate::trash::TrashBackend for Silent {
    fn delete(&self, _: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
        panic!("nobody could cancel this")
    }
    fn delete_watched(
        &self,
        paths: &[PathBuf],
        _: &mut crate::recycle::Load,
        watch: &crate::trash::Watch,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        let start = std::time::Instant::now();
        watch.asking(|| {
            while !watch.is_cut() {
                assert!(start.elapsed().as_secs() < 60, "never cancelled");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let why = crate::trash::finder_cancelled_msg();
        paths.iter().map(|p| (p.clone(), Err(why.into()))).collect()
    }
    fn list(&self) -> Result<Vec<crate::trash::TrashEntry>, String> {
        self.0.list()
    }
    fn restore(&self, items: &[crate::trash::TrashEntry]) -> crate::trash::RestoreResult {
        self.0.restore(items)
    }
    fn purge(&self, items: &[crate::trash::TrashEntry]) -> Result<(), String> {
        self.0.purge(items)
    }
    fn open_os_trash(&self) -> Result<(), String> {
        self.0.open_os_trash()
    }
    fn supports_view(&self) -> bool {
        false
    }
}

/// HDIR-410: the pane says why nothing goes on, and the stop ends it.
#[test]
fn a_discard_that_waits_for_the_finder_says_so_and_can_be_stopped() {
    let Some(tmp) = three() else { return };
    let was = std::fs::read(tmp.path().join("a")).unwrap();
    let mut app = open(tmp.path());
    app.trash = Arc::new(Silent(crate::trash::fake::FakeTrash::new()));
    stand_on(&mut app, "a · 바뀜");
    hit(&mut app, 'd');
    yes(&mut app);
    let finder = |a: &App| {
        a.git_write
            .job
            .as_ref()
            .map(|j| Arc::clone(&j.progress.finder))
    };
    wait_for(&mut app, "the Finder", |a| {
        finder(a).is_some_and(|f| f.unanswered().is_some())
    });
    // (the app sees the call before the clock moves)
    app.tick();
    app.stop_git_write();
    for _ in 0..3 {
        super::git_pane::later(&mut app);
    }
    app.tick();
    assert!(!finder(&app).unwrap().is_cut(), "it may answer yet");
    super::git_pane::later(&mut app);
    app.tick();
    wait_for(&mut app, "the end", |a| a.git_write.job.is_none());
    assert_eq!(std::fs::read(tmp.path().join("a")).unwrap(), was);
    let told = says(&app);
    assert!(
        told.contains("1개는 취소해서 그대로 둠") && told.contains("Finder가 띄운 창"),
        "{told}"
    );
    assert!(app.fail_box.is_empty());
}

#[test]
fn the_pane_tells_of_a_finder_that_does_not_answer() {
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    app.trash = Arc::new(Silent(crate::trash::fake::FakeTrash::new()));
    stand_on(&mut app, "a · 바뀜");
    hit(&mut app, 'd');
    yes(&mut app);
    let finder = |a: &App| {
        a.git_write
            .job
            .as_ref()
            .map(|j| Arc::clone(&j.progress.finder))
    };
    wait_for(&mut app, "the Finder", |a| {
        finder(a).is_some_and(|f| f.unanswered().is_some())
    });
    // (the app sees the call before the clock moves)
    app.tick();
    let writing = |a: &App| a.git.as_ref().unwrap().writing.clone().unwrap_or_default();
    for _ in 0..3 {
        super::git_pane::later(&mut app);
    }
    app.tick();
    assert!(!writing(&app).contains("Finder"), "{}", writing(&app));
    super::git_pane::later(&mut app);
    app.tick();
    assert!(writing(&app).contains("Finder의 답을"), "{}", writing(&app));
    finder(&app).unwrap().cut();
    wait_for(&mut app, "the end", |a| a.git_write.job.is_none());
}

/// hdir ends while the files are on their way to the trash.
#[test]
fn quitting_in_the_middle_of_a_discard_tells_where_to_look() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let Some(tmp) = three() else { return };
    let mut app = open(tmp.path());
    let trash = Arc::new(crate::trash::fake::FakeTrash::new());
    let gate = Arc::new(AtomicBool::new(false));
    *trash.gate.lock().unwrap() = Some(Arc::clone(&gate));
    app.trash = Arc::clone(&trash) as _;
    stand_on(&mut app, "a · 바뀜");
    hit(&mut app, 'd');
    yes(&mut app);
    // (the trash is read right before; no stop is heard after that)
    wait_for(&mut app, "the trash", |_| {
        trash.item_list_calls.load(Ordering::SeqCst) > 0
    });
    let mut said = Vec::new();
    assert!(!app.quit_git_write(Instant::now(), &mut said));
    gate.store(true, Ordering::SeqCst);
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("git status와 휴지통"), "{said}");
}
