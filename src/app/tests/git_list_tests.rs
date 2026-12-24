//! The history, branches and stashes in the Git pane (HDIR-329).

use super::git_pane::{app_at, changed, loaded, odd, open, screen, stand_on, wait_for};
use super::*;
use crate::git_run::testrepo::{commit_all, repo, write};
use crate::gitstat::testgit::{alone, git};

/// Noon, so that it is the same day in (nearly) every time zone.
fn commit_on(d: &std::path::Path, day: &str, subject: &str) {
    git(d, &["add", "-A"]);
    let date = format!("--date=2001-02-{day}T12:00:00+0000");
    git(d, &["commit", "-q", &date, "-m", subject]);
}

/// Three commits: `a.txt` made, changed, and `한글.txt` made.
fn history() -> Option<TempDir> {
    let tmp = repo()?;
    let d = tmp.path();
    write(d, "a.txt", "one\n");
    commit_on(d, "03", "첫 커밋");
    write(d, "a.txt", "two\n");
    commit_on(d, "04", "second");
    write(d, "sub/한글.txt", "new\n");
    commit_on(d, "05", "third");
    Some(tmp)
}

fn go(app: &mut App, keys: &str) {
    for c in keys.chars() {
        let code = match c {
            '\n' => KeyCode::Enter,
            '<' => KeyCode::Esc,
            'v' => KeyCode::Down,
            c => KeyCode::Char(c),
        };
        press(app, code);
        loaded(app);
    }
}

fn diffed(app: &mut App) -> String {
    wait_for(app, "the diff", |a| {
        a.compare.as_ref().is_some_and(|c| !c.running())
    });
    screen(app, 120, 24)
}

/// The hash of `rev`, as short as it is shown.
fn hash(d: &std::path::Path, rev: &str) -> String {
    let out = std::process::Command::new("git")
        .envs(alone())
        .arg("-C")
        .arg(d)
        .args(["rev-parse", rev])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim()[..7].to_string()
}

#[test]
fn h_lists_the_commits_and_enter_goes_down_to_a_diff() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    let mut app = open(d);
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("[g 변경 0] h 기록  b 브랜치  s stash"));
    go(&mut app, "h");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("[h 기록]"), "{shown}");
    let at = |what: &str| {
        shown
            .find(what)
            .unwrap_or_else(|| panic!("{what}\n{shown}"))
    };
    assert!(at("third") < at("second") && at("second") < at("첫 커밋"));
    assert!(shown.contains(&format!(" {} 01-02-05 third", hash(d, "HEAD"))));
    go(&mut app, "\n");
    assert!(screen(&mut app, 120, 24).contains("A  sub/한글.txt"));
    go(&mut app, "<");
    // down into `second`
    go(&mut app, "v\n");
    let (new, old) = (hash(d, "HEAD~1"), hash(d, "HEAD~2"));
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains(&format!("기록 › {new} second")), "{shown}");
    assert!(shown.contains("M  a.txt") && !shown.contains("한글.txt"));
    assert!(shown.contains("a.txt · 바뀜") && shown.contains("Esc 뒤로"));
    press(&mut app, KeyCode::Enter);
    let shown = diffed(&mut app);
    for want in [
        format!("a.txt ({old})"),
        format!("a.txt ({new})"),
        "one".into(),
        "two".into(),
    ] {
        assert!(shown.contains(&want), "{want}\n{shown}");
    }
    // and up again, a step each, to the same line
    press(&mut app, KeyCode::Esc);
    assert!(app.compare.is_none());
    assert!(screen(&mut app, 120, 24).contains("› "));
    go(&mut app, "<");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("[h 기록]"), "{shown}");
    assert!(shown.contains(&format!("{new} · 2001-02-04")), "{shown}");
    press(&mut app, KeyCode::Esc);
    assert!(app.git.is_none());
}

#[test]
fn a_narrow_list_gives_up_the_author_then_the_day() {
    let Some(tmp) = history() else { return };
    let mut app = open(tmp.path());
    go(&mut app, "h");
    // (from 80 on the pane has half of the screen)
    for (width, day, author) in [
        (40, false, false),
        (60, true, false),
        (79, true, true),
        (80, false, false),
        (120, true, false),
        (160, true, true),
    ] {
        let shown = screen(&mut app, width, 24);
        let line = shown.lines().find(|l| l.contains("third")).unwrap();
        assert_eq!(line.contains("01-02-05"), day, "{width}: {line}");
        assert_eq!(line.contains("01-02-05 t  "), author, "{width}: {line}");
        assert!(line.contains(&hash(tmp.path(), "HEAD")), "{width}: {line}");
    }
}

#[test]
fn the_first_commit_and_a_merge_have_files_too() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    git(d, &["switch", "-q", "-c", "side", "HEAD~1"]);
    write(d, "side.txt", "1\n");
    commit_on(d, "06", "on the side");
    git(d, &["switch", "-q", "main"]);
    git(d, &["merge", "-q", "--no-ff", "-m", "merged", "side"]);
    let mut app = open(d);
    go(&mut app, "h\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("병합 커밋: 첫 부모와 비교 ("), "{shown}");
    assert!(shown.contains("A  side.txt") && !shown.contains("한글.txt"));
    go(&mut app, "<");
    press(&mut app, KeyCode::End);
    loaded(&mut app);
    go(&mut app, "\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("첫 커밋") && shown.contains("A  a.txt"));
    press(&mut app, KeyCode::Enter);
    let shown = diffed(&mut app);
    assert!(shown.contains("(없음) (없음)"), "{shown}");
}

#[test]
fn the_end_of_a_shallow_clone_says_what_is_not_here() {
    let Some(tmp) = history() else { return };
    let other = tempfile::tempdir().unwrap();
    let slashes = tmp.path().to_str().unwrap().replace('\\', "/");
    let from = format!("file:///{}", slashes.trim_start_matches('/'));
    let copy = other.path().join("copy");
    let to = copy.to_str().unwrap();
    git(other.path(), &["clone", "-q", "--depth=1", &from, to]);
    let mut app = open(&copy);
    go(&mut app, "h\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("부모 커밋이 이 컴퓨터에 없음"), "{shown}");
    assert!(!shown.contains("A  "), "{shown}");
}

#[test]
fn no_commits_yet_and_no_branch_checked_out() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    let mut app = open(d);
    go(&mut app, "h");
    assert!(screen(&mut app, 120, 24).contains("아직 커밋이 없음"));
    write(d, "a", "1\n");
    commit_all(d, "alone");
    git(d, &["switch", "-q", "--detach"]);
    // what was read is old after `r`: here, and in the other lists
    go(&mut app, "r");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("alone") && shown.contains("HEAD 분리됨"));
    go(&mut app, "\n");
    assert!(screen(&mut app, 120, 24).contains("A  a"));
}

/// `n` commits on `main`, by the one git command that is fast at it.
fn many(d: &std::path::Path, n: usize) {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .envs(alone())
        .arg("-C")
        .arg(d)
        .args(["fast-import", "--quiet", "--force"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut text = String::new();
    for i in 1..=n {
        let subject = format!("no {i:04}");
        let at = 981_201_600 + i;
        text += &format!(
            "commit refs/heads/main\ncommitter t <t@t> {at} +0000\ndata {}\n{subject}\n",
            subject.len()
        );
    }
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(text.as_bytes()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn the_history_is_read_on_as_the_cursor_goes_down() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    many(d, 450);
    let mut app = open(d);
    let rows = |app: &App| app.git.as_ref().unwrap().rows_for_test();
    go(&mut app, "h");
    assert_eq!(rows(&app), 200);
    // a commit made meanwhile does not shift what follows
    git(d, &["commit", "-q", "--allow-empty", "-m", "meanwhile"]);
    for want in [400, 450, 450] {
        press(&mut app, KeyCode::End);
        loaded(&mut app);
        assert_eq!(rows(&app), want);
    }
    // (all of it is here: nothing more is asked for)
    press(&mut app, KeyCode::End);
    assert!(!app.git.as_ref().unwrap().loading());
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("no 0001") && !shown.contains("meanwhile"));
    for i in ["0003", "0002"] {
        assert_eq!(shown.matches(&format!("no {i}")).count(), 1, "{shown}");
    }
    // `r` finds it, reads as much as there was, and stays on the commit
    go(&mut app, "r");
    assert_eq!(rows(&app), 451);
    assert!(screen(&mut app, 120, 24).contains(" · t · no 0001"));
    press(&mut app, KeyCode::Home);
    assert!(screen(&mut app, 120, 24).contains("meanwhile"));
}

/// Only going down reads on, and before the last line is reached.
#[test]
fn going_down_near_the_end_reads_on_and_going_up_does_not() {
    let Some(tmp) = repo() else { return };
    many(tmp.path(), 450);
    let mut app = open(tmp.path());
    let reads = |app: &App| app.git.as_ref().unwrap().loading();
    go(&mut app, "h/no 030\n");
    assert_eq!(app.git.as_ref().unwrap().rows_for_test(), 10);
    press(&mut app, KeyCode::Up);
    assert!(!reads(&app));
    press(&mut app, KeyCode::Down);
    assert!(reads(&app));
}

/// A filter that matches nothing reads one more part for each key, not all
/// of a history without end.
#[test]
fn a_filter_reads_no_more_than_a_key_asks_for() {
    let Some(tmp) = repo() else { return };
    many(tmp.path(), 450);
    let mut app = open(tmp.path());
    go(&mut app, "h/no 0010\n");
    assert!(screen(&mut app, 120, 24).contains("읽은 200개에는 없음 · ↓"));
    go(&mut app, "v");
    assert!(screen(&mut app, 120, 24).contains("읽은 400개에는 없음 · ↓"));
    go(&mut app, "v");
    assert!(screen(&mut app, 120, 24).contains(" no 0010"));
    // the filter is of this list alone
    go(&mut app, "g");
    assert!(!screen(&mut app, 120, 24).contains("/no 0010"));
    go(&mut app, "h");
    assert!(screen(&mut app, 120, 24).contains("/no 0010"));
}

#[test]
fn b_lists_the_branches_and_enter_shows_the_history_of_one() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    let away = tempfile::tempdir().unwrap();
    git(d, &["branch", "old", "HEAD~2"]);
    git(d, &["update-ref", "refs/remotes/origin/far", "HEAD~1"]);
    let tree = away.path().join("tree");
    git(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            tree.to_str().unwrap(),
        ],
    );
    let mut app = open(d);
    go(&mut app, "b");
    let shown = screen(&mut app, 120, 24);
    for want in [
        "[b 브랜치 4]",
        "── 로컬 (3) ──",
        " * main",
        " + other",
        "   old",
        "── 원격 (1) ──",
        "   origin/far",
    ] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    // the day is the one of the history
    let old = shown.lines().find(|l| l.contains("   old ")).unwrap();
    assert!(old.contains("01-02-03"), "{old}");
    stand_on(&mut app, "other · 다른 작업 폴더에서 씀");
    stand_on(&mut app, "old · ");
    go(&mut app, "\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("브랜치 › old"), "{shown}");
    assert!(shown.contains("첫 커밋") && !shown.contains("second"));
    go(&mut app, "\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("브랜치 › old › ") && shown.contains("A  a.txt"));
    // another list and back: it is where it was left
    go(&mut app, "gb");
    assert!(screen(&mut app, 120, 24).contains("브랜치 › old › "));
    go(&mut app, "<<");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("[b 브랜치 4]") && shown.contains("old · "));
    // and the letter once more is the way up
    go(&mut app, "\n\nb");
    assert!(screen(&mut app, 120, 24).contains("[b 브랜치 4]"));
}

#[test]
fn s_lists_the_stashes_with_the_files_that_were_not_tracked() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    let mut app = open(d);
    go(&mut app, "s");
    assert!(screen(&mut app, 120, 24).contains("stash 없음"));
    write(d, "a.txt", "put away\n");
    git(d, &["stash", "push", "-q", "-m", "older"]);
    write(d, "a.txt", "newer\n");
    write(d, "untracked.txt", "u\n");
    git(d, &["stash", "push", "-q", "-u", "-m", "newer"]);
    go(&mut app, "r");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("[s stash 2]"), "{shown}");
    assert!(shown.find("main: newer") < shown.find("main: older"));
    go(&mut app, "\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("stash › stash@{0}"), "{shown}");
    assert!(shown.contains("M  a.txt") && shown.contains("A  untracked.txt"));
    press(&mut app, KeyCode::Enter);
    let shown = diffed(&mut app);
    let base = format!("a.txt ({})", hash(d, "HEAD"));
    assert!(shown.contains("a.txt (stash@{0})") && shown.contains(&base));
}

/// Whoever wrote the commit chose the text.
#[test]
fn text_of_the_repository_does_not_reach_the_terminal_as_it_is() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    let evil = "e\u{1b}[31mvil\u{202e}txt";
    write(d, "a", "1\n");
    git(d, &["add", "-A"]);
    let author = format!("--author={evil} <a@b>");
    git(d, &["commit", "-q", &author, "-m", evil]);
    git(d, &["branch", "x\u{202e}y"]);
    write(d, "a", "2\n");
    git(d, &["stash", "push", "-q", "-m", evil]);
    let mut app = open(d);
    for list in ["h", "\n", "b", "\n", "s", "\n"] {
        go(&mut app, list);
        for width in [60, 160] {
            let shown = screen(&mut app, width, 24);
            // (the screen drops what it cannot show: what stands for it is
            // what tells that the pane took it out)
            assert!(!shown.contains(['\u{1b}', '\u{202e}']), "{list:?}");
            let want = if app.git.as_ref().is_some_and(|p| p.rows_for_test() == 2) {
                "x?y"
            } else {
                "e?[31mvil?txt"
            };
            assert!(shown.contains(want), "{list:?} {width}\n{shown}");
            // what is left of them where one was not taken out
            for bare in ["e[31m", "viltxt", "xy"] {
                assert!(!shown.contains(bare), "{list:?} {width}\n{shown}");
            }
        }
    }
    // the name of the branch is in the title too
    git(d, &["switch", "-q", "x\u{202e}y"]);
    go(&mut app, "gr");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains(" · x?y"), "{shown}");
}

#[test]
fn a_list_that_fails_leaves_the_others() {
    let Some(tmp) = history() else { return };
    std::fs::write(tmp.path().join(".git/index"), "no index").unwrap();
    let mut app = app_at(tmp.path());
    screen(&mut app, 120, 24);
    app.panel_action(Action::Git);
    loaded(&mut app);
    assert!(screen(&mut app, 120, 24).contains("git 오류"));
    // the commit checked out is known from the branches
    go(&mut app, "h");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("third") && !shown.contains("git 오류"));
    // git itself wants the index for the files of a commit
    go(&mut app, "\n");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("기록 › ") && shown.contains("git 오류"));
    go(&mut app, "<");
    assert!(!screen(&mut app, 120, 24).contains("git 오류"));
    go(&mut app, "b");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("* main") && !shown.contains("git 오류"));
    go(&mut app, "g");
    assert!(screen(&mut app, 120, 24).contains("git 오류"));
}

/// Every list opens the repository first: its settings may have changed.
#[test]
fn a_list_of_a_repository_that_must_be_asked_about_is_not_read() {
    let Some(tmp) = odd() else { return };
    let d = tmp.path();
    git(d, &["config", "--unset", "strange.key"]);
    let mut app = open(d);
    git(d, &["config", "strange.key", "1"]);
    go(&mut app, "h");
    let shown = screen(&mut app, 120, 24);
    assert!(shown.contains("strange.key") && !shown.contains("01-"));
    // going around does not try to open it, only `r` and a yes do
    press(&mut app, KeyCode::Char('b'));
    assert!(!app.git.as_ref().unwrap().loading());
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_some());
}

#[test]
fn letters_the_menu_and_hangul_in_the_lists() {
    let Some(tmp) = history() else { return };
    let mut app = open(tmp.path());
    for (key, want) in [
        ('h', "[h 기록]"),
        ('b', "[b 브랜치"),
        ('s', "[s stash"),
        ('g', "[g 변경"),
    ] {
        type_str(&mut app, "\\");
        assert!(app.leader.is_some());
        press(&mut app, KeyCode::Char(key));
        loaded(&mut app);
        assert!(screen(&mut app, 120, 24).contains(want), "{want}");
    }
    // ㅗ is on the h key
    press(&mut app, KeyCode::Char('ㅗ'));
    assert!(app.hangul_notice.is_some());
    assert!(!app.git.as_ref().unwrap().loading());
}

#[test]
fn o_goes_to_a_file_of_a_commit_and_e_is_for_the_changes() {
    let Some(tmp) = history() else { return };
    let mut app = open(tmp.path());
    app.editor_vars = (None, Some("vim".into()));
    go(&mut app, "h");
    let said = |app: &App| app.status.clone().unwrap_or_default();
    go(&mut app, "o");
    assert!(said(&app).contains("파일 목록에서만"), "{}", said(&app));
    go(&mut app, "e");
    assert!(said(&app).contains("변경 목록에서만"), "{}", said(&app));
    go(&mut app, "\ne");
    assert!(said(&app).contains("변경 목록에서만"), "{}", said(&app));
    assert!(!app.has_pending_edit());
    press(&mut app, KeyCode::Char('o'));
    wait_for(&mut app, "the folder", |a| {
        a.panels[0].cwd.ends_with("sub") && name_at(a, 0) == "한글.txt"
    });
}

/// The names of the lists fit every width, the one on screen marked.
#[test]
fn the_names_of_the_lists_at_every_width() {
    let Some(tmp) = changed() else { return };
    let mut app = open(tmp.path());
    go(&mut app, "bsg");
    for width in [40, 60, 79, 80, 120] {
        let shown = screen(&mut app, width, 24);
        let line = shown.lines().find(|l| l.contains("기록")).unwrap();
        for want in ["[g 변경", "h 기록", "b 브랜치", "s stash"] {
            assert!(line.contains(want), "{width}: {want}\n{shown}");
        }
    }
}

fn tab_of_changes(app: &mut App) -> String {
    let shown = screen(app, 120, 24);
    let line = shown.lines().find(|l| l.contains("g 변경")).unwrap();
    line.split("h 기록").next().unwrap().to_string()
}

/// `r` pressed while something is read is not forgotten, whatever list is
/// chosen before that read ends.
#[test]
fn a_reload_outlives_a_change_of_list() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    for (n, keys) in ["hrg", "hrb", "hrsg"].into_iter().enumerate() {
        let mut app = open(d);
        write(d, &format!("new{n}"), "1\n");
        // (`press` alone does not take what the worker sent)
        type_str(&mut app, keys);
        loaded(&mut app);
        let line = tab_of_changes(&mut app);
        assert!(line.contains(&format!("변경 {}", n + 1)), "{keys}: {line}");
    }
    // the read that `r` itself started goes on too
    let mut app = open(d);
    go(&mut app, "h");
    write(d, "last", "1\n");
    type_str(&mut app, "rg");
    loaded(&mut app);
    assert!(tab_of_changes(&mut app).contains("변경 4"));
}

#[test]
fn a_key_near_the_end_does_not_stop_a_reload() {
    let Some(tmp) = repo() else { return };
    let d = tmp.path();
    many(d, 450);
    let mut app = open(d);
    go(&mut app, "h");
    write(d, "new", "1\n");
    type_str(&mut app, "r");
    press(&mut app, KeyCode::End);
    loaded(&mut app);
    assert!(tab_of_changes(&mut app).contains("변경 1"));
}

/// The status that failed says nothing of the commit checked out now.
#[test]
fn a_failed_status_does_not_keep_the_history_old() {
    for read_before in [true, false] {
        let Some(tmp) = history() else { return };
        let d = tmp.path();
        let mut app = open(d);
        if read_before {
            go(&mut app, "hg");
        }
        git(d, &["commit", "-q", "--allow-empty", "-m", "brand new"]);
        std::fs::write(d.join(".git/index"), "no index").unwrap();
        go(&mut app, "r");
        assert!(screen(&mut app, 120, 24).contains("git 오류"));
        go(&mut app, "h");
        let shown = screen(&mut app, 120, 24);
        assert!(shown.contains("brand new"), "{read_before}\n{shown}");
        // and again after another failure
        go(&mut app, "rgrh");
        assert!(screen(&mut app, 120, 24).contains("brand new"));
    }
}

/// The repository did not open once: what is shown from before then is read
/// again before it looks like new.
#[test]
fn after_a_failed_opening_every_list_is_read_again() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    let mut app = open(d);
    go(&mut app, "bg");
    let (own, aside) = (d.join(".git"), d.join("aside"));
    std::fs::rename(&own, &aside).unwrap();
    go(&mut app, "r");
    assert!(screen(&mut app, 120, 24).contains("저장소가 아닙니다"));
    std::fs::rename(&aside, &own).unwrap();
    write(d, "new", "1\n");
    git(d, &["branch", "later"]);
    go(&mut app, "h");
    assert!(screen(&mut app, 120, 24).contains("third"));
    assert!(tab_of_changes(&mut app).contains("변경 1"));
    go(&mut app, "b");
    assert!(screen(&mut app, 120, 24).contains("later"));
}

#[test]
fn a_list_is_read_again_only_when_it_may_have_changed() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    let mut app = open(d);
    let reads = |app: &App| app.git.as_ref().unwrap().loading();
    go(&mut app, "hbgr");
    // the same commit is checked out: the history is the same
    press(&mut app, KeyCode::Char('h'));
    assert!(!reads(&app));
    press(&mut app, KeyCode::Char('b'));
    assert!(reads(&app));
    loaded(&mut app);
    git(d, &["commit", "-q", "--allow-empty", "-m", "brand new"]);
    go(&mut app, "grh");
    assert!(screen(&mut app, 120, 24).contains("brand new"));
}

#[test]
fn r_shows_what_a_shallow_clone_was_given_later() {
    let Some(tmp) = history() else { return };
    let other = tempfile::tempdir().unwrap();
    let slashes = tmp.path().to_str().unwrap().replace('\\', "/");
    let from = format!("file:///{}", slashes.trim_start_matches('/'));
    let copy = other.path().join("copy");
    let to = copy.to_str().unwrap();
    git(other.path(), &["clone", "-q", "--depth=1", &from, to]);
    let mut app = open(&copy);
    // the files of its last commit: up and down again finds them
    go(&mut app, "h\n");
    assert!(screen(&mut app, 120, 24).contains("부모 커밋이 이 컴퓨터에 없음"));
    git(&copy, &["fetch", "-q", "--unshallow"]);
    go(&mut app, "<\n");
    assert!(screen(&mut app, 120, 24).contains("한글.txt"));
    // and the history itself, with `r`
    let copy = other.path().join("copy2");
    let to = copy.to_str().unwrap();
    git(other.path(), &["clone", "-q", "--depth=1", &from, to]);
    let mut app = open(&copy);
    go(&mut app, "h");
    assert!(!screen(&mut app, 120, 24).contains("second"));
    git(&copy, &["fetch", "-q", "--unshallow"]);
    go(&mut app, "r");
    assert!(screen(&mut app, 120, 24).contains("second"));
}

#[test]
fn the_hint_says_what_esc_does_now() {
    let Some(tmp) = history() else { return };
    let mut app = open(tmp.path());
    for (keys, want) in [
        ("h", "Esc 닫기"),
        ("\n", "Esc 뒤로"),
        ("f", "Esc 뒤로"),
        ("/a\n", "Esc 거르기 끔"),
        ("<", "Esc 뒤로"),
        ("<", "Esc 전체 끔"),
        ("<", "Esc 닫기"),
    ] {
        go(&mut app, keys);
        let shown = screen(&mut app, 120, 24);
        assert!(shown.contains(want), "{keys:?} {want}\n{shown}");
    }
}

/// Of a long way the middle gives way: the commit says where one is.
#[test]
fn a_long_branch_name_leaves_the_commit_in_view() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    git(
        d,
        &["branch", "feature/a-long-name-of-a-branch-that-goes-on"],
    );
    let mut app = open(d);
    go(&mut app, "b\n\n");
    let shown = screen(&mut app, 40, 24);
    assert!(shown.contains("브랜치 › fea"), "{shown}");
    assert!(shown.contains(&format!("› {}", hash(d, "HEAD"))), "{shown}");
}

/// The file of an old commit need not be there any more, nor its folder.
#[test]
fn o_on_a_file_that_is_gone_says_so() {
    let Some(tmp) = history() else { return };
    let d = tmp.path();
    for gone in ["sub/한글.txt", "sub"] {
        let gone = d.join(gone);
        if gone.is_dir() {
            std::fs::remove_dir(&gone).unwrap();
        } else {
            std::fs::remove_file(&gone).unwrap();
        }
        let mut app = open(d);
        go(&mut app, "h\n");
        press(&mut app, KeyCode::Char('o'));
        wait_for(&mut app, "a word about it", |a| a.status.is_some());
        let said = app.status.clone().unwrap();
        assert!(said.contains("sub") || said.contains("한글.txt"), "{said}");
    }
}

/// A list that failed is tried again on the way back to it, also when the
/// status was still being read.
#[test]
fn a_failed_list_of_files_is_tried_again() {
    let Some(tmp) = history() else { return };
    let index = tmp.path().join(".git/index");
    let good = std::fs::read(&index).unwrap();
    let mut app = open(tmp.path());
    go(&mut app, "h");
    std::fs::write(&index, "no index").unwrap();
    go(&mut app, "\n");
    assert!(screen(&mut app, 120, 24).contains("git 오류"));
    std::fs::write(&index, &good).unwrap();
    go(&mut app, "g");
    type_str(&mut app, "rh");
    loaded(&mut app);
    assert!(screen(&mut app, 120, 24).contains("한글.txt"));
    // without `r` too
    go(&mut app, "<");
    std::fs::write(&index, "no index").unwrap();
    go(&mut app, "\ng");
    std::fs::write(&index, &good).unwrap();
    go(&mut app, "h");
    assert!(screen(&mut app, 120, 24).contains("한글.txt"));
}
