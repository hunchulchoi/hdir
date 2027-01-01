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
