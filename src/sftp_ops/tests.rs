use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::CAP_OF_TEST;
use crate::remote_ops;
use crate::session::RemoteSession;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeCmd, ok, sftp_session};

const HOME_MSG: &str = "삭제 거부: 원격 홈 디렉터리(또는 상위)는 지울 수 없음";
const SYSTEM_MSG: &str = "시스템 폴더나 그 안의 것은 지울 수 없음";
const CHANGED_MSG: &str = "편집하는 동안 원격 파일이 바뀌어 교체하지 않음";
const RESTORED_MSG: &str = "원격 파일 쓰기 실패, 원본을 복원함";

fn file(data: &str) -> Node {
    Node::File(data.as_bytes().to_vec())
}

struct Env {
    fs: FakeFs,
    cmd: Arc<FakeCmd>,
    s: Arc<RemoteSession>,
}

fn env(home: &'static str, nodes: &[(&str, Node)]) -> Env {
    let mut all = vec![(home, Node::Dir)];
    all.extend_from_slice(nodes);
    let fs = FakeFs::new(home, &all);
    let cmd = FakeCmd::new(|_| ok(""));
    let s = sftp_session(cmd.clone(), &fs);
    Env { fs, cmd, s }
}

fn unix(nodes: &[(&str, Node)]) -> Env {
    env("/home/u", nodes)
}

fn win(nodes: &[(&str, Node)]) -> Env {
    env("/C:/Users/u", nodes)
}

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn delete(e: &Env, dir: &str, names: &[&str]) -> Result<(), String> {
    let names: Vec<OsString> = names.iter().map(OsString::from).collect();
    remote_ops::delete(&e.s, &p(dir), &names)
}

impl Env {
    fn has(&self, path: &str) -> bool {
        self.fs.node(path).is_some()
    }

    fn text(&self, path: &str) -> String {
        String::from_utf8(self.fs.file(path).expect(path)).unwrap()
    }

    fn set(&self, f: impl FnOnce(&mut crate::sftp_fake::Tree)) {
        f(&mut self.fs.tree.lock().unwrap())
    }

    /// Nothing was asked to be removed.
    fn untouched(&self) -> bool {
        self.fs.asked(13).is_empty() && self.fs.asked(15).is_empty()
    }
}

// ---- new folder, new file, rename

#[test]
fn sftp_mkdir_makes_the_folder_and_says_when_the_name_is_there() {
    let e = unix(&[("/home/u/old", file("x"))]);
    let made = remote_ops::mkdir(&e.s, &p("/home/u"), "새 폴더 'a'").unwrap();
    assert_eq!(made, p("/home/u/새 폴더 'a'"));
    assert!(matches!(e.fs.node("/home/u/새 폴더 'a'"), Some(Node::Dir)));
    let err = remote_ops::mkdir(&e.s, &p("/home/u"), "old").unwrap_err();
    assert_eq!(err, "이미 존재함: old");
}

#[test]
fn sftp_new_file_is_made_only_where_nothing_is() {
    let e = unix(&[("/home/u/old", file("keep"))]);
    let made = remote_ops::new_file(&e.s, &p("/home/u"), "새 \"글\".txt").unwrap();
    assert_eq!(made, p("/home/u/새 \"글\".txt"));
    assert_eq!(e.text("/home/u/새 \"글\".txt"), "");
    let err = remote_ops::new_file(&e.s, &p("/home/u"), "old").unwrap_err();
    assert_eq!(err, "이미 존재함: old");
    assert_eq!(e.text("/home/u/old"), "keep");
}

#[test]
fn sftp_names_a_windows_server_would_change_are_refused() {
    let e = win(&[("/C:/Users/u/f", file("x"))]);
    let dir = p("/C:/Users/u");
    for name in ["f:s", "a.", "a ", "nul", "a\\b"] {
        for r in [
            remote_ops::mkdir(&e.s, &dir, name),
            remote_ops::new_file(&e.s, &dir, name),
            remote_ops::rename(&e.s, &dir.join("f"), name),
        ] {
            let err = r.unwrap_err();
            assert!(
                err.contains("Windows") || err == "잘못된 이름",
                "{name}: {err}"
            );
        }
    }
    assert!(e.fs.asked(3).is_empty() && e.fs.asked(14).is_empty() && e.fs.asked(18).is_empty());
}

#[test]
fn sftp_rm_empty_takes_only_an_empty_plain_file() {
    let e = unix(&[
        ("/home/u/empty", file("")),
        ("/home/u/full", file("x")),
        ("/home/u/unsaid", file("")),
        ("/home/u/link", Node::Link("empty")),
    ]);
    e.set(|t| t.no_size.push("/home/u/unsaid".into()));
    for name in ["full", "unsaid", "link", "gone"] {
        let err = remote_ops::rm_empty(&e.s, &p("/home/u").join(name)).unwrap_err();
        assert_eq!(err, remote_ops::not_empty_msg(), "{name}");
    }
    assert!(e.untouched());
    remote_ops::rm_empty(&e.s, &p("/home/u/empty")).unwrap();
    assert!(!e.has("/home/u/empty"));
}

#[test]
fn sftp_rmdir_takes_only_a_plain_empty_folder() {
    let e = win(&[
        ("/C:/Users/u/empty", Node::Dir),
        ("/C:/Users/u/full/x", file("x")),
        ("/C:/Users/u/junction", Node::Junction("/C:/Users/u/empty2")),
        ("/C:/Users/u/empty2", Node::Dir),
    ]);
    for name in ["full", "junction"] {
        assert!(
            remote_ops::rmdir(&e.s, &p("/C:/Users/u").join(name)).is_err(),
            "{name}"
        );
        assert!(e.has(&format!("/C:/Users/u/{name}")));
    }
    remote_ops::rmdir(&e.s, &p("/C:/Users/u/empty")).unwrap();
    assert!(!e.has("/C:/Users/u/empty"));
}

#[test]
fn sftp_rename_never_replaces() {
    let e = unix(&[("/home/u/a b", file("a")), ("/home/u/한글", file("h"))]);
    let err = remote_ops::rename(&e.s, &p("/home/u/a b"), "한글").unwrap_err();
    assert_eq!(err, "이미 존재함: 한글");
    assert_eq!(
        (e.text("/home/u/a b"), e.text("/home/u/한글")),
        ("a".into(), "h".into())
    );
    let to = remote_ops::rename(&e.s, &p("/home/u/a b"), "c 'd'").unwrap();
    assert_eq!(to, p("/home/u/c 'd'"));
    assert_eq!(e.text("/home/u/c 'd'"), "a");
    assert!(!e.has("/home/u/a b"));
}

#[test]
fn sftp_rename_of_the_case_alone_where_the_server_takes_both_for_one() {
    let e = win(&[("/C:/Users/u/Read.me", file("r"))]);
    e.set(|t| t.folds = true);
    remote_ops::rename(&e.s, &p("/C:/Users/u/Read.me"), "read.ME").unwrap();
    assert_eq!(e.text("/C:/Users/u/read.ME"), "r");
    assert!(!e.has("/C:/Users/u/Read.me"));

    let mut e = win(&[("/C:/Users/u/Read.me", file("r"))]);
    e.set(|t| (t.folds, t.no_posix_rename) = (true, true));
    // (a server says what it can when it is connected to)
    e.s = sftp_session(e.cmd.clone(), &e.fs);
    let err = remote_ops::rename(&e.s, &p("/C:/Users/u/Read.me"), "read.ME").unwrap_err();
    assert_eq!(err, "이미 존재함: read.ME");

    // two files on a server that tells them apart
    let e = unix(&[("/home/u/a", file("1")), ("/home/u/A", file("2"))]);
    let err = remote_ops::rename(&e.s, &p("/home/u/a"), "A").unwrap_err();
    assert_eq!(err, "이미 존재함: A");
    assert_eq!(e.text("/home/u/A"), "2");
}

/// `posix-rename` there deletes an empty folder that only changes its case.
#[test]
fn sftp_rename_of_the_case_alone_keeps_a_folder_on_windows() {
    let e = win(&[
        ("/C:/Users/u/empty", Node::Dir),
        ("/C:/Users/u/full/x", file("x")),
        ("/C:/Users/u/keep/k", file("k")),
        ("/C:/Users/u/junc", Node::Junction("/C:/Users/u/keep")),
    ]);
    e.set(|t| t.folds = true);
    for (old, new) in [("empty", "EMPTY"), ("full", "Full"), ("junc", "JUNC")] {
        let from = p("/C:/Users/u").join(old);
        remote_ops::rename(&e.s, &from, new).unwrap();
        assert!(e.has(&format!("/C:/Users/u/{new}")), "{new}");
        assert!(!e.has(&format!("/C:/Users/u/{old}")), "{old}");
    }
    assert_eq!(e.text("/C:/Users/u/Full/x"), "x");
    assert_eq!(e.text("/C:/Users/u/keep/k"), "k");
    assert!(!e.fs.paths().iter().any(|p| p.contains(".hdir-name-")));
}

#[test]
fn sftp_rename_of_a_folders_case_that_fails_half_way_goes_back() {
    let e = win(&[("/C:/Users/u/dir/x", file("x"))]);
    e.set(|t| {
        t.folds = true;
        t.refuse_rename_to = Some("/C:/Users/u/DIR".into());
    });
    remote_ops::rename(&e.s, &p("/C:/Users/u/dir"), "DIR").unwrap_err();
    assert_eq!(e.text("/C:/Users/u/dir/x"), "x");
    assert!(!e.fs.paths().iter().any(|p| p.contains(".hdir-name-")));
}

/// Where the folder is when an answer to one of the two renames is lost.
#[test]
fn sftp_rename_of_a_folders_case_without_an_answer_says_where_it_is() {
    let made = || {
        let e = win(&[("/C:/Users/u/dir/x", file("x"))]);
        e.set(|t| t.folds = true);
        (e, Arc::new(AtomicBool::new(false)))
    };
    let rename =
        |e: &Env, flag: &AtomicBool| super::rename_with(&e.s, &p("/C:/Users/u/dir"), "DIR", flag);
    // the first was never done
    let (e, flag) = made();
    e.set(|t| t.lose_rename = Some(flag.clone()));
    let err = rename(&e, &flag).unwrap_err();
    assert!(err.contains("이름이 바뀌지 않음"), "{err}");
    assert_eq!(e.text("/C:/Users/u/dir/x"), "x");
    // the first was
    let (e, flag) = made();
    e.set(|t| t.mute_rename = Some((flag.clone(), None)));
    let err = rename(&e, &flag).unwrap_err();
    let left = e.fs.paths();
    let left = left.iter().find(|p| p.ends_with("/x")).unwrap();
    let left = left.strip_suffix("/x").unwrap();
    assert!(left.contains(".hdir-name-"), "{left}");
    assert!(err.contains(&format!("폴더가 {left}(으)로 남음")), "{err}");
    // the second was
    let (e, flag) = made();
    e.set(|t| t.quiet_rename_to = Some(("/C:/Users/u/DIR".into(), flag.clone())));
    assert_eq!(rename(&e, &flag).unwrap(), p("/C:/Users/u/DIR"));
    assert!(flag.load(Ordering::SeqCst));
    assert_eq!(e.text("/C:/Users/u/DIR/x"), "x");
}

#[test]
fn sftp_rename_without_an_answer_looks_at_both_names() {
    let e = unix(&[("/home/u/a", file("1"))]);
    let flag = Arc::new(AtomicBool::new(false));
    e.set(|t| t.mute_rename = Some((flag.clone(), None)));
    let to = super::rename_with(&e.s, &p("/home/u/a"), "b", &flag).unwrap();
    assert_eq!(to, p("/home/u/b"));

    let flag = Arc::new(AtomicBool::new(false));
    e.set(|t| t.lose_rename = Some(flag.clone()));
    let err = super::rename_with(&e.s, &p("/home/u/b"), "c", &flag).unwrap_err();
    assert!(err.contains("바뀌지 않음"), "{err}");
    assert_eq!(e.text("/home/u/b"), "1");
}

// ---- delete (fake server only: its tree is in memory)

#[test]
fn sftp_delete_takes_files_folders_and_links_as_links() {
    let e = unix(&[
        ("/home/u/w/d/한글 '파일'", file("1")),
        ("/home/u/w/d/e/new\nline", file("2")),
        ("/home/u/w/d/out", Node::Link("/home/u/keep")),
        ("/home/u/w/d/fifo", Node::Special),
        ("/home/u/w/l", Node::Link("/home/u/keep")),
        ("/home/u/w/a b", file("3")),
        ("/home/u/w/stay", file("4")),
        ("/home/u/keep/x", file("x")),
    ]);
    delete(&e, "/home/u/w", &["d", "l", "a b"]).unwrap();
    let left: Vec<String> =
        e.fs.paths()
            .into_iter()
            .filter(|p| p.starts_with("/home/u/w/"))
            .collect();
    assert_eq!(left, ["/home/u/w/stay"]);
    assert_eq!(e.text("/home/u/keep/x"), "x");
    // a connection of its own
    assert_eq!(e.cmd.sftp_opens.lock().unwrap().len(), 1);
}

#[test]
fn sftp_delete_refuses_the_home_and_above_before_anything_goes() {
    let e = unix(&[("/home/note", file("n")), ("/way", Node::Link("/home"))]);
    for (dir, names) in [
        ("/home", &["note", "u"][..]),
        ("/", &["home"]),
        ("/way", &["note", "u"]),
        ("/home", &["U"]),
    ] {
        e.set(|t| {
            t.nodes.entry("/home/U".into()).or_insert(Node::Dir);
        });
        let err = delete(&e, dir, names).unwrap_err();
        assert_eq!(err, HOME_MSG, "{dir} {names:?}");
    }
    assert!(e.untouched(), "{:?}", e.fs.asked(13));
    assert!(e.has("/home/note"));

    let w = win(&[("/C:/x", file("x"))]);
    for (dir, name) in [
        ("/", "C:"),
        ("/C:/Users", "u"),
        ("/C:/Users", "U"),
        ("/C:", "Users"),
    ] {
        let err = delete(&w, dir, &[name]).unwrap_err();
        assert!(
            err == HOME_MSG || err.contains(SYSTEM_MSG),
            "{dir} {name}: {err}"
        );
    }
    assert!(w.untouched());
}

#[test]
fn sftp_delete_fails_closed_when_the_folder_cannot_be_resolved() {
    let e = unix(&[("/home/u/w/f", file("f"))]);
    e.set(|t| t.denied.push("/home/u/w".into()));
    let err = delete(&e, "/home/u/w", &["f"]).unwrap_err();
    assert_eq!(err, "삭제 거부: 원격 현재 경로를 확인할 수 없음");
    assert!(e.untouched());
}

#[test]
fn sftp_delete_refuses_the_system_folders_of_a_windows_server() {
    let names = [
        "Windows",
        "program files",
        "Program Files (x86)",
        "ProgramData",
        "USERS",
        "$Recycle.Bin",
        "System Volume Information",
        "Recovery",
        "Boot",
    ];
    let mut nodes = vec![("/D:/plain", file("p")), ("/C:/Users/other/f", file("f"))];
    let paths: Vec<String> = names
        .iter()
        .flat_map(|n| [format!("/C:/{n}/x"), format!("/D:/{n}/x")])
        .collect();
    nodes.extend(paths.iter().map(|p| (p.as_str(), file("s"))));
    let e = win(&nodes);
    for name in names {
        for drive in ["/C:", "/D:"] {
            let err = delete(&e, drive, &[name]).unwrap_err();
            assert!(
                err.contains(SYSTEM_MSG) || err == HOME_MSG,
                "{drive} {name}: {err}"
            );
        }
    }
    let err = delete(&e, "/C:/Users", &["other"]).unwrap_err();
    assert!(err.contains(SYSTEM_MSG), "{err}");
    assert!(e.untouched());
    // deeper than the listed places it goes
    delete(&e, "/C:/Users/other", &["f"]).unwrap();
}

/// What belongs to Windows itself is refused however deep it lies.
#[test]
fn sftp_delete_refuses_what_is_in_the_windows_folder() {
    let e = win(&[
        ("/C:/Windows/System32/drivers/etc/hosts", file("h")),
        ("/C:/Windows/notepad.exe", file("n")),
        ("/C:/Windows/Temp/old/x", file("t")),
        ("/C:/Program Files/App/x", file("a")),
    ]);
    for (dir, name) in [
        ("/C:/Windows", "System32"),
        ("/C:/Windows", "notepad.exe"),
        ("/C:/Windows", "Temp"),
        ("/C:/WINDOWS/system32", "drivers"),
        ("/C:/Windows/System32/drivers/etc", "hosts"),
    ] {
        let err = delete(&e, dir, &[name]).unwrap_err();
        assert!(err.contains(SYSTEM_MSG), "{dir} {name}: {err}");
    }
    assert!(e.untouched());
    delete(&e, "/C:/Windows/Temp", &["old"]).unwrap();
    delete(&e, "/C:/Program Files", &["App"]).unwrap();
}

#[test]
fn sftp_delete_of_a_folder_on_windows_needs_a_surely_plain_way() {
    let e = win(&[
        ("/C:/real/d/x", file("x")),
        ("/C:/real/f", file("f")),
        ("/C:/jump", Node::Junction("/C:/real")),
        ("/C:/LONGNA~1/d/x", file("x")),
        ("/C:/real/SHORT~2/x", file("x")),
    ]);
    for (dir, name) in [
        ("/C:/jump", "d"),
        ("/C:/LONGNA~1", "d"),
        ("/C:/real", "SHORT~2"),
    ] {
        let err = delete(&e, dir, &[name]).unwrap_err();
        assert!(err.contains("삭제 거부"), "{dir} {name}: {err}");
    }
    assert!(e.untouched());
    // files are not under this rule
    delete(&e, "/C:/jump", &["f"]).unwrap();
    assert!(!e.has("/C:/real/f") && e.has("/C:/real/d/x"));
}

#[test]
fn sftp_delete_on_windows_takes_junctions_and_folder_links_alone() {
    let e = win(&[
        ("/C:/w/d/j", Node::Junction("/C:/keep")),
        ("/C:/w/d/l", Node::Link("/C:/keep")),
        ("/C:/w/j", Node::Junction("/C:/keep")),
        ("/C:/w/l", Node::Link("/C:/keep")),
        ("/C:/keep/x", file("x")),
    ]);
    delete(&e, "/C:/w", &["d", "j", "l"]).unwrap();
    assert!(!e.fs.paths().iter().any(|p| p.starts_with("/C:/w/")));
    assert_eq!(e.text("/C:/keep/x"), "x");
    assert!(!e.fs.asked(13).iter().any(|p| p.contains("keep")));
}

#[test]
fn sftp_delete_refuses_a_folder_anybody_could_swap() {
    let nodes = [("/srv/w/d/sub/x", file("x")), ("/srv/w/f", file("f"))];
    for open in ["/srv/w", "/srv/w/d", "/srv/w/d/sub"] {
        let e = unix(&nodes);
        e.set(|t| {
            t.modes.insert(open.into(), 0o040_777);
        });
        let err = delete(&e, "/srv/w", &["d"]).unwrap_err();
        assert!(err.contains("다른 사용자가 쓸 수 있는"), "{open}: {err}");
        assert!(e.has("/srv/w/d/sub/x"), "{open}");
    }
    // with the sticky bit, or writable by the group alone
    for mode in [0o041_777, 0o040_775] {
        let e = unix(&nodes);
        e.set(|t| {
            for at in ["/srv/w", "/srv/w/d"] {
                t.modes.insert(at.into(), mode);
            }
        });
        delete(&e, "/srv/w", &["d"]).unwrap();
        assert!(!e.has("/srv/w/d"));
    }
}

#[test]
fn sftp_delete_goes_on_past_what_it_cannot_delete_and_says_so() {
    let e = win(&[
        ("/C:/w/d/kept", file("k")),
        ("/C:/w/d/other", file("o")),
        ("/C:/w/z", file("z")),
    ]);
    e.set(|t| t.readonly.push("/C:/w/d/kept".into()));
    let err = delete(&e, "/C:/w", &["d", "z"]).unwrap_err();
    let want = "2개 중 1개만 지움 (폴더 안에서는 1개 더): ";
    assert!(err.starts_with(want), "{err}");
    assert!(err.contains("kept"), "{err}");
    assert_eq!(err.matches("kept").count(), 1, "{err}");
    assert!(e.has("/C:/w/d/kept") && !e.has("/C:/w/d/other") && !e.has("/C:/w/z"));
}

#[test]
fn sftp_delete_reads_a_cut_listing_again() {
    let e = unix(&[
        ("/home/u/w/d/1", file("")),
        ("/home/u/w/d/2", file("")),
        ("/home/u/w/d/3", file("")),
        ("/home/u/w/d/4", file("")),
        ("/home/u/w/d/5", file("")),
    ]);
    CAP_OF_TEST.set(Some(2));
    let done = delete(&e, "/home/u/w", &["d"]);
    CAP_OF_TEST.set(None);
    done.unwrap();
    assert!(!e.has("/home/u/w/d"));
}

#[test]
fn sftp_delete_says_when_something_appears_meanwhile() {
    let e = unix(&[("/home/u/w/d/x", file("x"))]);
    e.set(|t| t.appears = Some("/home/u/w/d/late".into()));
    let err = delete(&e, "/home/u/w", &["d"]).unwrap_err();
    assert!(err.starts_with("d: ") || err.contains(": d: "), "{err}");
    assert!(
        e.has("/home/u/w/d/late"),
        "what came later is not listed, so it stays"
    );
}

#[test]
fn sftp_delete_cancelled_stops_and_says_how_far() {
    let e = unix(&[("/home/u/w/a", file("")), ("/home/u/w/b", file(""))]);
    let cancel = Arc::new(AtomicBool::new(false));
    e.set(|t| t.at_remove = Some(cancel.clone()));
    let names = [OsString::from("a"), OsString::from("b")];
    let err = super::delete(&e.s, &p("/home/u/w"), &names, &cancel).unwrap_err();
    assert_eq!(err, "삭제를 취소함: 2개 중 1개 지움");
    assert!(cancel.load(Ordering::SeqCst));
    assert!(e.has("/home/u/w/b"));
}

#[test]
fn sftp_delete_cancelled_inside_a_folder_says_what_went_there() {
    let files: Vec<String> = (0..20).map(|i| format!("/home/u/w/d/{i:02}")).collect();
    let nodes: Vec<(&str, Node)> = files.iter().map(|f| (f.as_str(), file(""))).collect();
    let e = unix(&nodes);
    let cancel = Arc::new(AtomicBool::new(false));
    e.set(|t| t.at_remove = Some(cancel.clone()));
    let err = super::delete(&e.s, &p("/home/u/w"), &["d".into()], &cancel).unwrap_err();
    let gone = files.iter().filter(|f| !e.has(f)).count();
    assert!(gone > 0 && gone < 20, "{gone}");
    assert_eq!(
        err,
        format!("삭제를 취소함: 1개 중 0개 지움 (폴더 안에서는 {gone}개 지움)")
    );
}

#[test]
fn sftp_delete_cancelled_before_it_starts_says_so() {
    let e = unix(&[("/home/u/w/a", file(""))]);
    let cancel = AtomicBool::new(true);
    let err = super::delete(&e.s, &p("/home/u/w"), &["a".into()], &cancel).unwrap_err();
    assert_eq!(err, "삭제를 취소함: 1개 중 0개 지움");
    assert!(e.untouched());
}

#[test]
fn sftp_delete_stops_below_the_depth_limit() {
    let deep = format!("/home/u/w/d{}/x", "/n".repeat(205));
    let e = unix(&[(deep.as_str(), file(""))]);
    let err = delete(&e, "/home/u/w", &["d"]).unwrap_err();
    assert!(err.contains("깊"), "{err}");
    assert!(e.has(&deep));
}

// ---- editing

/// The file as F4 takes it, then `text` in the local copy.
fn edited(e: &Env, path: &str, text: &str) -> remote_ops::EditCopy {
    let copy = remote_ops::fetch(&e.s, &p(path), true).unwrap();
    std::fs::write(&copy.local, text).unwrap();
    copy
}

fn save(e: &Env, path: &str, copy: &remote_ops::EditCopy) -> Result<(), String> {
    remote_ops::upload_replace(&e.s, &copy.local, &p(path), &copy.remote)
}

fn leftovers(e: &Env) -> Vec<String> {
    let all = e.fs.paths();
    all.into_iter()
        .filter(|p| p.contains(".hdir-edit-"))
        .collect()
}

#[test]
fn sftp_fetch_for_edit_stamps_size_time_and_hash() {
    let e = unix(&[("/home/u/f", file("abc"))]);
    let copy = remote_ops::fetch(&e.s, &p("/home/u/f"), true).unwrap();
    assert_eq!(std::fs::read(&copy.local).unwrap(), b"abc");
    assert_eq!(
        String::from_utf8(copy.remote).unwrap(),
        "3 3000 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn sftp_save_writes_into_the_same_file() {
    for copy_data in [false, true] {
        let e = unix(&[("/home/u/한글 '파일'", file("the old, longer content"))]);
        let path = "/home/u/한글 '파일'";
        e.set(|t| {
            t.copy_data = copy_data;
            t.modes.insert(path.into(), 0o100_640);
        });
        let copy = edited(&e, path, "new");
        save(&e, path, &copy).unwrap();
        assert_eq!(e.text(path), "new", "{copy_data}");
        assert_eq!(e.fs.tree.lock().unwrap().modes[path], 0o100_640);
        assert!(leftovers(&e).is_empty());
        assert!(e.fs.asked(18).is_empty(), "never renamed over");
        let copied =
            e.fs.tree
                .lock()
                .unwrap()
                .log
                .iter()
                .filter(|(k, _)| *k == 200)
                .count();
        // fsync of both, and copy-data where there is one
        assert_eq!(copied, 2 + usize::from(copy_data), "{copy_data}");
    }
}

#[test]
fn sftp_save_goes_to_the_file_a_link_leads_to() {
    for e in [
        unix(&[
            ("/home/u/real/f", file("old")),
            ("/home/u/l", Node::Link("real/f")),
        ]),
        win(&[
            ("/C:/Users/u/real/f", file("old")),
            ("/C:/Users/u/l", Node::Link("real/f")),
        ]),
    ] {
        let home = e.fs.home;
        let link = format!("{home}/l");
        let copy = edited(&e, &link, "new");
        save(&e, &link, &copy).unwrap();
        assert_eq!(e.text(&format!("{home}/real/f")), "new", "{home}");
        assert!(matches!(e.fs.node(&link), Some(Node::Link(_))));
        assert!(leftovers(&e).is_empty());
    }
}

#[test]
fn sftp_save_touches_nothing_when_the_file_changed() {
    let e = unix(&[("/home/u/f", file("old"))]);
    let copy = edited(&e, "/home/u/f", "mine");
    e.set(|t| {
        t.nodes.insert("/home/u/f".into(), file("his"));
    });
    assert_eq!(save(&e, "/home/u/f", &copy).unwrap_err(), CHANGED_MSG);
    assert_eq!(e.text("/home/u/f"), "his");
    assert!(e.fs.asked(6).is_empty());
}

/// The upload beside it may take minutes.
#[test]
fn sftp_save_touches_nothing_when_the_file_changed_during_the_upload() {
    for his in ["his", "old"] {
        let e = unix(&[("/home/u/f", file("old"))]);
        let copy = edited(&e, "/home/u/f", "mine");
        e.set(|t| t.saves = Some(("/home/u/f".into(), his)));
        assert_eq!(save(&e, "/home/u/f", &copy).unwrap_err(), CHANGED_MSG);
        assert_eq!(e.text("/home/u/f"), his);
        assert!(leftovers(&e).is_empty());
    }
}

/// Between the look at the old content and the write.
#[test]
fn sftp_save_touches_nothing_when_the_file_changed_once_it_was_read() {
    for his in ["his", "old"] {
        let e = unix(&[("/home/u/f", file("old"))]);
        let copy = edited(&e, "/home/u/f", "mine");
        e.set(|t| t.saves_after_read = Some(("/home/u/f".into(), his)));
        assert_eq!(save(&e, "/home/u/f", &copy).unwrap_err(), CHANGED_MSG);
        assert_eq!(e.text("/home/u/f"), his);
        assert!(leftovers(&e).is_empty());
    }
}

/// Two saves of one file, and one that ended.
#[test]
fn sftp_notes_of_saves_are_kept_apart() {
    let (e, other) = (unix(&[]), unix(&[]));
    let at = p("/home/u/f");
    let one = super::half_written_until_dropped(&e.s, &at, "one".into());
    let two = super::half_written_until_dropped(&e.s, &at, "two".into());
    super::leave_note(&e.s, &at, "left".into());
    drop(one);
    assert_eq!(super::half_written(&e.s, &at), vec!["two"]);
    assert!(super::half_written(&other.s, &at).is_empty());
    assert_eq!(super::take_left(&e.s, &at).as_deref(), Some("left"));
    assert_eq!(super::take_left(&e.s, &at), None);
    drop(two);
    assert!(super::half_written(&e.s, &at).is_empty());
}

/// A later session may lie in memory where one that is gone lay.
#[test]
fn sftp_note_of_a_session_that_is_gone_is_not_told_for_another() {
    let at = p("/home/u/f");
    for i in 0..60 {
        let e = unix(&[]);
        assert_eq!(super::take_left(&e.s, &at), None, "{i}");
        super::leave_note(&e.s, &at, "left".into());
    }
}

/// On Unix a removed file still takes what is written into it.
#[test]
fn sftp_save_of_a_file_removed_meanwhile_is_not_told_as_saved() {
    let e = unix(&[("/home/u/f", file("old"))]);
    let copy = edited(&e, "/home/u/f", "mine");
    e.set(|t| t.removes_too = Some("/home/u/f".into()));
    let err = save(&e, "/home/u/f", &copy).unwrap_err();
    assert!(err.contains("지워지거나 이름이 바뀜"), "{err}");
}

/// A server that says it has `copy-data` and fails at it.
#[test]
fn sftp_save_sends_again_where_the_copy_on_the_server_fails() {
    let e = unix(&[("/home/u/f", file("the old, longer content"))]);
    let copy = edited(&e, "/home/u/f", "new");
    e.set(|t| {
        t.copy_data = true;
        t.fail_writes = Some(("/home/u/f".into(), 1));
    });
    save(&e, "/home/u/f", &copy).unwrap();
    assert_eq!(e.text("/home/u/f"), "new");
    assert!(leftovers(&e).is_empty());
}

#[test]
fn sftp_save_refuses_a_folder_anybody_can_write_to() {
    let e = unix(&[("/tmp/open/f", file("old"))]);
    let copy = edited(&e, "/tmp/open/f", "mine");
    e.set(|t| {
        t.modes.insert("/tmp/open".into(), 0o040_777);
    });
    let err = save(&e, "/tmp/open/f", &copy).unwrap_err();
    assert!(err.contains("sticky"), "{err}");
    assert_eq!(e.text("/tmp/open/f"), "old");
    assert!(e.fs.asked(6).is_empty());
}

#[test]
fn sftp_save_of_a_read_only_file_changes_nothing() {
    let e = win(&[("/C:/Users/u/f", file("old"))]);
    let copy = edited(&e, "/C:/Users/u/f", "mine");
    e.set(|t| t.readonly.push("/C:/Users/u/f".into()));
    let err = save(&e, "/C:/Users/u/f", &copy).unwrap_err();
    assert!(err.contains("쓸 수 없음"), "{err}");
    assert_eq!(e.text("/C:/Users/u/f"), "old");
    assert!(leftovers(&e).is_empty());
}

#[test]
fn sftp_save_that_fails_half_way_puts_the_old_content_back() {
    for copy_data in [false, true] {
        let e = unix(&[("/home/u/f", file("old content"))]);
        let copy = edited(&e, "/home/u/f", "a new and longer content");
        e.set(|t| {
            t.copy_data = copy_data;
            // (the copy on the server, and then what is sent)
            t.fail_writes = Some(("/home/u/f".into(), 1 + usize::from(copy_data)));
        });
        let err = save(&e, "/home/u/f", &copy).unwrap_err();
        assert!(err.starts_with(RESTORED_MSG), "{err}");
        assert_eq!(e.text("/home/u/f"), "old content");
        assert!(leftovers(&e).is_empty());
    }
}

/// The old content kept on this computer, as the message names it.
fn kept_original(err: &str) -> Vec<u8> {
    let from = err.find("원본 사본: ").expect(err) + "원본 사본: ".len();
    let path = Path::new(err[from..].split([',', ')']).next().unwrap());
    let data = std::fs::read(path).unwrap();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    data
}

#[test]
fn sftp_save_on_a_line_that_breaks_leaves_the_new_content_on_the_server() {
    let e = unix(&[("/home/u/f", file("old content"))]);
    let copy = edited(&e, "/home/u/f", "new content");
    e.set(|t| t.cut_write_to = Some("/home/u/f".into()));
    let err = save(&e, "/home/u/f", &copy).unwrap_err();
    let left = leftovers(&e);
    assert_eq!(left.len(), 1, "{err}");
    assert!(err.contains(&left[0]), "{err}");
    assert_eq!(e.text(&left[0]), "new content");
    assert_eq!(kept_original(&err), b"old content");
}

#[test]
fn sftp_save_whose_restore_fails_too_keeps_both() {
    let e = unix(&[("/home/u/f", file("old content"))]);
    let copy = edited(&e, "/home/u/f", "new content");
    e.set(|t| t.fail_writes = Some(("/home/u/f".into(), 2)));
    let err = save(&e, "/home/u/f", &copy).unwrap_err();
    let left = leftovers(&e);
    assert!(left.len() == 1 && err.contains(&left[0]), "{err}");
    assert_eq!(kept_original(&err), b"old content");
}

/// The old content that is left behind is for this user only.
#[cfg(windows)]
#[test]
fn sftp_save_keeps_the_old_content_closed() {
    use crate::platform::test_lets_everyone_in as everyone;
    let t = tempfile::tempdir().unwrap();
    let temp = t.path().join("temp");
    std::fs::create_dir(&temp).unwrap();
    crate::testutil::open_to_everyone(&temp);
    let e = unix(&[("/home/u/f", file("old content"))]);
    let copy = edited(&e, "/home/u/f", "new content");
    e.set(|t| t.fail_writes = Some(("/home/u/f".into(), 2)));
    let to = p("/home/u/f");
    super::upload_in(&e.s, &copy.local, &to, &copy.remote, &temp).unwrap_err();
    let kept: Vec<_> = std::fs::read_dir(&temp).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    let old = kept[0].path().join("original");
    assert!(!everyone(&kept[0].path()) && !everyone(&old));
    assert_eq!(std::fs::read(&old).unwrap(), b"old content");
}

// ---- the real sftp-server of this computer, in a temp folder

#[cfg(unix)]
#[test]
fn sftp_real_server_makes_renames_saves_and_deletes() {
    let Some(server) = crate::testutil::sftp_server() else {
        eprintln!("skipped: no sftp-server");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::create_dir_all(root.join("keep")).unwrap();
    std::fs::write(root.join("keep/x"), "x").unwrap();
    let argv: Vec<OsString> = vec![server.into()];
    let connect = move || crate::sftp::Sftp::start(&argv, std::time::Duration::from_secs(30));
    let cmd = FakeCmd::new(|_| ok(""));
    cmd.serve_sftp(connect.clone());
    let s = RemoteSession::new_sftp(
        "real".into(),
        unix(&[]).s.target.clone(),
        cmd,
        connect().unwrap(),
        false,
        root.join("home").into_os_string().into_encoded_bytes(),
    );
    let w = remote_ops::mkdir(&s, &root, "작업 'w'").unwrap();
    let f = remote_ops::new_file(&s, &w, "a b").unwrap();
    assert!(remote_ops::new_file(&s, &w, "a b").is_err());
    let f = remote_ops::rename(&s, &f, "c \"d\"").unwrap();
    std::fs::write(&f, "old content").unwrap();
    std::os::unix::fs::symlink(root.join("keep"), w.join("out")).unwrap();
    let copy = remote_ops::fetch(&s, &f, true).unwrap();
    std::fs::write(&copy.local, "new").unwrap();
    remote_ops::upload_replace(&s, &copy.local, &f, &copy.remote).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
    assert_eq!(std::fs::read_dir(&w).unwrap().count(), 2, "no part is left");
    remote_ops::delete(&s, &root, &[w.file_name().unwrap().into()]).unwrap();
    assert!(!w.exists());
    assert_eq!(std::fs::read_to_string(root.join("keep/x")).unwrap(), "x");
}
