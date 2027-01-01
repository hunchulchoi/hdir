use super::*;
use crate::journal::{FAILED, OK, PARTIAL};

fn p(s: &str) -> PathBuf {
    Path::new("/d").join(s)
}

fn seen(ino: u64, mode: u32, dir: bool) -> Option<Seen> {
    Some(Seen {
        mode,
        owner: (500, 500),
        id: (1, ino),
        dir,
        mtime: None,
        ctime: None,
    })
}

const DONE: Option<Ended<'static>> = Some(Ended {
    failed: &[],
    cancelled: false,
});

#[test]
fn journal_perm_records_each_value_before_and_after() {
    let items = [
        (p("a b"), seen(1, 0o644, false), seen(1, 0o600, false)),
        (p("한's"), seen(2, 0o600, false), seen(2, 0o600, false)),
        (p("gone"), None, None),
    ];
    let e = draft(Op::Chmod, &items, false, DONE).entry;
    // what did not change is not named
    assert_eq!(e.items.len(), 1);
    let i = &e.items[0];
    assert_eq!(i.name.shown(), "a b");
    assert_eq!((i.mode_was, i.mode_now), (Some(0o644), Some(0o600)));
    assert_eq!((i.dev, i.ino, i.result.as_str()), (Some(1), Some(1), OK));
    assert_eq!(e.src.unwrap().dir.os(), Path::new("/d").as_os_str());
}

#[test]
fn journal_perm_records_an_owner_change() {
    let mut now = seen(1, 0o644, false);
    now.as_mut().unwrap().owner = (500, 20);
    let items = [(p("a"), seen(1, 0o644, false), now)];
    let e = draft(Op::Chown, &items, false, DONE).entry;
    let i = &e.items[0];
    assert_eq!(
        (i.owner_was, i.owner_now),
        (Some((500, 500)), Some((500, 20)))
    );
    assert_eq!((i.mode_was, i.mode_now), (None, None));
}

#[test]
fn journal_perm_a_failure_a_cancel_and_a_change_that_did_not_end() {
    let failed = vec![(p("a"), "/d/a: not permitted".to_string())];
    let same = || (p("a"), seen(1, 0o644, false), seen(1, 0o644, false));
    let ended = Some(Ended {
        failed: &failed,
        cancelled: false,
    });
    let e = draft(Op::Chmod, &[same()], false, ended).entry;
    assert_eq!(e.items[0].result, FAILED);
    assert!(!e.wrote());
    // not waited for: how far it came is not known
    let e = draft(
        Op::Chmod,
        &[(p("a"), seen(1, 0o644, false), None)],
        false,
        None,
    )
    .entry;
    assert_eq!(
        (e.items[0].result.as_str(), e.items[0].mode_now),
        (PARTIAL, None)
    );
}

#[test]
fn journal_perm_a_recursive_change_marks_the_folders_only() {
    let items = [
        (p("dir"), seen(1, 0o755, true), seen(1, 0o755, true)),
        (p("file"), seen(2, 0o644, false), seen(2, 0o755, false)),
    ];
    let e = draft(Op::Chmod, &items, true, DONE).entry;
    let got: Vec<_> = e
        .items
        .iter()
        .map(|i| (i.name.shown(), i.recursive))
        .collect();
    // the folder is there also when its own mode stayed
    assert_eq!(
        got,
        [("dir".to_string(), true), ("file".to_string(), false)]
    );
    let below = vec![(p("dir").join("x"), "no".to_string())];
    let ended = Some(Ended {
        failed: &below,
        cancelled: false,
    });
    let e = draft(Op::Chmod, &items[..1], true, ended).entry;
    assert_eq!(e.items[0].result, PARTIAL);
}

#[test]
fn journal_perm_a_server_change_has_no_values() {
    let e = server_draft(Op::Chmod, "prod", &[p("a")], true).entry;
    assert_eq!(e.src.as_ref().unwrap().kind, "remote");
    assert_eq!(
        (e.items[0].result.as_str(), e.items[0].mode_was),
        (OK, None)
    );
    let e = server_draft(Op::Chown, "prod", &[p("a")], false).entry;
    assert_eq!(e.items[0].result, PARTIAL);
}

#[test]
fn journal_perm_notes_the_change_before_it_is_made() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a b");
    std::fs::write(&file, "x").unwrap();
    let slot = Slot::default();
    let paths = [file];
    let report = noted(&slot, Op::Chmod, &paths, false, || {
        // what is there if hdir does not wait for the change
        let early = slot.lock().unwrap().clone();
        let entry = early.expect("a note").entry;
        assert_eq!(entry.items.len(), usize::from(cfg!(unix)));
        Err("refused".to_string())
    });
    assert!(report.is_err());
    assert!(slot.lock().unwrap().is_none(), "nothing was begun");
}

#[cfg(unix)]
#[test]
fn journal_perm_records_the_times_after_the_change() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a b");
    std::fs::write(&file, "x").unwrap();
    let slot = Slot::default();
    let paths = [file.clone()];
    noted(&slot, Op::Chmod, &paths, false, || {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        Ok(crate::perms::BatchReport::default())
    })
    .unwrap();
    let item = slot.lock().unwrap().take().unwrap().entry.items.remove(0);
    let m = std::fs::metadata(&file).unwrap();
    let nanos = |s: i64, n: i64| s * 1_000_000_000 + n;
    assert_eq!(item.mtime, Some(nanos(m.mtime(), m.mtime_nsec())));
    assert_eq!(item.ctime, Some(nanos(m.ctime(), m.ctime_nsec())));
}

/// [`crate::perms::put_back`] looks for itself, whatever was checked before.
#[cfg(unix)]
#[test]
fn journal_perm_put_back_guards_the_item_the_value_and_links() {
    use crate::perms::{PutBack, put_back};
    use std::os::unix::fs::{PermissionsExt, symlink};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a b");
    std::fs::write(&file, "x").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777;
    let id = see(&file).unwrap().id;
    let back = PutBack::Mode {
        now: 0o600,
        was: 0o644,
        times: None,
    };
    assert!(put_back(&file, (id.0, id.1 + 1), back).is_err(), "another");
    let stale = PutBack::Mode {
        now: 0o640,
        was: 0o644,
        times: None,
    };
    assert!(put_back(&file, id, stale).is_err(), "changed");
    let link = tmp.path().join("link");
    symlink(&file, &link).unwrap();
    let of_link = see(&link).unwrap();
    let through = PutBack::Mode {
        now: of_link.mode,
        was: 0o777,
        times: None,
    };
    assert!(put_back(&link, of_link.id, through).is_err(), "a link");
    assert_eq!(mode(), 0o600);
    put_back(&file, id, back).unwrap();
    assert_eq!(mode(), 0o644);
}

/// Set-id bits go back only on what is as the change left it, by the look of
/// the one that gives them.
#[cfg(unix)]
#[test]
fn journal_perm_put_back_gives_setid_bits_only_to_what_was_not_touched() {
    use crate::perms::{PutBack, put_back};
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a b");
    std::fs::write(&file, "x").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777;
    let now = see(&file).unwrap();
    let times = now.mtime.zip(now.ctime);
    let back = |was, times| PutBack::Mode {
        now: 0o700,
        was,
        times,
    };
    let (mtime, ctime) = times.unwrap();
    for other in [None, Some((mtime + 1, ctime)), Some((mtime, ctime + 1))] {
        let said = put_back(&file, now.id, back(0o4700, other)).unwrap_err();
        assert!(said.contains("setuid"), "{said}");
        assert_eq!(mode(), 0o700);
    }
    put_back(&file, now.id, back(0o4700, times)).unwrap();
    assert_eq!(mode(), 0o4700);
    // other bits do not ask for the times
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
    put_back(&file, now.id, back(0o640, None)).unwrap();
    assert_eq!(mode(), 0o640);
}

/// Another item under the name between the look and the change.
#[cfg(target_os = "linux")]
#[test]
fn journal_perm_put_back_changes_the_item_it_looked_at() {
    use crate::perms::{PutBack, put_back_meddled};
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let (file, kept) = (tmp.path().join("a"), tmp.path().join("kept"));
    std::fs::write(&file, "x").unwrap();
    let set = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    set(&file, 0o600).unwrap();
    let id = see(&file).unwrap().id;
    let back = PutBack::Mode {
        now: 0o600,
        was: 0o644,
        times: None,
    };
    put_back_meddled(&file, id, back, || {
        std::fs::rename(&file, &kept).unwrap();
        std::fs::write(&file, "another").unwrap();
        set(&file, 0o600).unwrap();
    })
    .unwrap();
    assert_eq!((mode(&kept), mode(&file)), (0o644, 0o600));
}

#[test]
fn journal_perm_a_server_change_that_did_nothing_is_told() {
    let paths = [p("a b"), p("ab")];
    let denied = "chmod: changing permissions of '/d/a b': Operation not permitted\n\
                  chmod: cannot access '/d/ab': No such file or directory";
    assert!(nothing_done(denied, &paths, false));
    // one of them is not named: it may be done
    let one = "chmod: changing permissions of '/d/ab': Operation not permitted";
    assert!(!nothing_done(one, &paths, false));
    // below a folder there is no telling
    assert!(!nothing_done(denied, &paths, true));
    // refused before anything was touched
    assert!(nothing_done("chown: invalid user: 'x'", &paths, true));
    assert!(!nothing_done("연결이 끊김", &paths, false));
    assert!(!nothing_done("", &paths, false));
}

/// A line names an item by its whole path, not by the end of another's.
#[test]
fn journal_perm_a_line_about_a_longer_path_is_not_about_this_one() {
    let paths = [PathBuf::from("/b"), PathBuf::from("/a/b")];
    let of_the_other = "chmod: changing permissions of '/a/b': Operation not permitted";
    assert!(!nothing_done(of_the_other, &paths, false), "/b was changed");
    let both = format!("{of_the_other}\nchmod: /b: Operation not permitted");
    assert!(nothing_done(&both, &paths, false));
    // a name with what ends a name in it
    let odd = [PathBuf::from("/a/b: c")];
    let line = "chmod: changing permissions of '/a/b: c': Operation not permitted";
    assert!(nothing_done(line, &odd, false));
    assert!(!nothing_done(line, &paths[1..], false));
}

/// One line is about one item: the longest name it can tell of.
#[test]
fn journal_perm_a_line_is_not_about_two_items() {
    for (paths, line) in [
        (
            ["/a/b", "/a/b's"],
            "chmod: changing permissions of \"/a/b's\": Operation not permitted",
        ),
        (
            ["/a/b", "/a/b: c"],
            "chmod: /a/b: c: Operation not permitted",
        ),
    ] {
        let paths = paths.map(PathBuf::from);
        assert!(!nothing_done(line, &paths, false), "{line}");
        assert!(nothing_done(line, &paths[1..], false), "{line}");
        let both = format!("{line}\nchmod: cannot access '/a/b': Input/output error");
        assert!(nothing_done(&both, &paths, false), "{both}");
    }
}

/// The first failure at or below a folder is told, and a file's own alone.
#[test]
fn journal_perm_a_failure_is_told_of_what_it_is_below() {
    let items = [
        (p("dir"), seen(1, 0o755, true), seen(1, 0o755, true)),
        (p("dir2"), seen(2, 0o755, true), seen(2, 0o755, true)),
        (p("file"), seen(3, 0o644, false), seen(3, 0o644, false)),
    ];
    let failed = vec![
        (p("dir").join("x"), "first".to_string()),
        (p("dir").join("y"), "second".to_string()),
        (p("file"), "own".to_string()),
    ];
    let ended = Some(Ended {
        failed: &failed,
        cancelled: false,
    });
    let e = draft(Op::Chmod, &items, true, ended).entry;
    let got: Vec<_> = (e.items.iter())
        .map(|i| (i.result.as_str(), i.reason.as_deref()))
        .collect();
    assert_eq!(
        got,
        [(PARTIAL, Some("first")), (OK, None), (FAILED, Some("own"))]
    );
}

fn by_server(
    slot: &Slot,
    paths: &[PathBuf],
    look: &dyn Fn() -> Option<Vec<crate::journal_undo::Found>>,
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let never = std::sync::atomic::AtomicBool::new(false);
    noted_server(
        slot,
        (Op::Chown, false),
        "prod",
        paths,
        &never,
        look,
        change,
    )
}

/// Cancelled while hdir looks at what is there, before it sends the change.
#[test]
fn journal_perm_a_server_change_cancelled_before_it_began_did_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (slot, cancel) = (Slot::default(), AtomicBool::new(false));
    let look = || {
        cancel.store(true, Ordering::Relaxed);
        None
    };
    let mut sent = false;
    let what = (Op::Chmod, false);
    let done = noted_server(&slot, what, "prod", &[p("a")], &cancel, &look, || {
        sent = true;
        Err(crate::session::cancelled_msg().into())
    });
    assert_eq!(done, Err(cancelled_before().to_string()));
    assert!(!sent);
    assert!(slot.lock().unwrap().is_none());
}

#[test]
fn journal_perm_a_server_change_that_failed_outright_leaves_no_record() {
    let paths = [p("a")];
    let slot = Slot::default();
    let all = "chown: changing ownership of '/d/a': Operation not permitted";
    let done = by_server(&slot, &paths, &|| None, || Err(all.into()));
    assert!(done.is_err());
    assert!(slot.lock().unwrap().is_none());
    // lost on the way: how far it came is not known
    let done = by_server(&slot, &paths, &|| None, || Err("끊김".into()));
    assert!(done.is_err());
    let left = slot.lock().unwrap().take().unwrap().entry;
    assert_eq!(left.items[0].result, PARTIAL);
}
