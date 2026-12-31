use super::*;
use std::collections::HashMap;

use crate::journal::{Item, Op, PARTIAL, Place, Stored};

#[derive(Default)]
struct Fake(HashMap<PathBuf, Found>);

impl Disk for Fake {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        Ok(self.0.get(path).cloned())
    }
}

fn p(s: &str) -> PathBuf {
    Path::new("/").join(s)
}

fn file(ino: u64, len: u64) -> Found {
    Found {
        id: Some((1, ino)),
        dir: false,
        file: true,
        len,
        mtime: Some(7),
        empty: len == 0,
    }
}

fn folder(ino: u64, empty: bool) -> Found {
    Found {
        id: Some((1, ino)),
        dir: true,
        file: false,
        len: 4096,
        mtime: Some(7),
        empty,
    }
}

/// An item as it was recorded of `found`.
fn item(name: &str, found: &Found) -> Item {
    let mut i = Item::new(name, None);
    let (dev, ino) = found.id.unwrap();
    (i.dev, i.ino, i.mtime) = (Some(dev), Some(ino), found.mtime);
    i.size = found.file.then_some(found.len);
    i
}

fn record(op: Op, items: Vec<Item>) -> Entry {
    let mut e = Entry::new(op);
    if !matches!(op, Op::Mkdir | Op::NewFile) {
        e.src = Some(Place::new(None, &p("from")));
    }
    if matches!(op, Op::Move | Op::Copy | Op::Mkdir | Op::NewFile) {
        e.dst = Some(Place::new(None, &p("to")));
    }
    e.items = items;
    e
}

fn skips(plan: &Plan) -> Vec<Option<Why>> {
    plan.rows.iter().map(|r| r.skip.clone()).collect()
}

fn planned(e: &Entry, disk: &Fake) -> Vec<Option<Why>> {
    skips(&plan(e, &[], disk, &Bin::NoView, None))
}

#[test]
fn journal_undo_which_records_cannot_be_undone() {
    let one = || vec![item("a", &file(1, 1))];
    for op in [
        Op::Move,
        Op::Rename,
        Op::BatchRename,
        Op::Mkdir,
        Op::NewFile,
        Op::Trash,
    ] {
        assert_eq!(cannot(&record(op, one())), None, "{op:?}");
    }
    assert_eq!(cannot(&record(Op::Copy, one())), Some(Cannot::Copy));
    assert_eq!(cannot(&record(Op::Delete, one())), Some(Cannot::Permanent));
    let mut remote = record(Op::Move, one());
    remote.dst = Some(Place::new(Some("서버"), &p("to")));
    assert_eq!(cannot(&remote), Some(Cannot::Server));
    let mut done = record(Op::Move, one());
    done.undone.done = vec![p("from").join("a")];
    assert_eq!(cannot(&done), Some(Cannot::AlreadyUndone));
    let failed = vec![Item::new("a", Some("no"))];
    assert_eq!(cannot(&record(Op::Move, failed)), Some(Cannot::Nothing));
}

#[test]
fn journal_undo_a_move_checks_identity_and_the_old_place() {
    let f = file(1, 5);
    let e = record(Op::Move, vec![item("a b", &f)]);
    let (now, was) = (p("to").join("a b"), p("from").join("a b"));
    let mut disk = Fake::default();
    assert_eq!(planned(&e, &disk), [Some(Why::Gone)]);
    disk.0.insert(now.clone(), f.clone());
    assert_eq!(planned(&e, &disk), [None]);
    let got = plan(&e, &[], &disk, &Bin::NoView, None);
    assert_eq!((&got.rows[0].now, &got.rows[0].was), (&now, &was));
    assert_eq!(got.rows[0].size, Some(5));
    // another file of that name, also with the number of the old one
    disk.0.insert(now.clone(), file(2, 5));
    assert_eq!(planned(&e, &disk), [Some(Why::OtherFile)]);
    disk.0.insert(now.clone(), file(1, 6));
    assert_eq!(planned(&e, &disk), [Some(Why::Changed)]);
    disk.0.insert(
        now.clone(),
        Found {
            mtime: Some(8),
            ..f.clone()
        },
    );
    assert_eq!(planned(&e, &disk), [Some(Why::Changed)]);
    disk.0.insert(now.clone(), f.clone());
    disk.0.insert(was, file(9, 1));
    assert_eq!(planned(&e, &disk), [Some(Why::Taken)]);
}

#[test]
fn journal_undo_without_identity_merged_or_partial_is_skipped() {
    let f = file(1, 5);
    let mut merged = item("m", &folder(2, false));
    merged.merged = true;
    let mut partial = item("p", &f);
    partial.result = PARTIAL.to_string();
    let mut unknown = item("u", &f);
    unknown.ino = None;
    let failed = Item::new("x", Some("no"));
    let mut e = record(Op::Move, vec![merged, partial, unknown, failed]);
    e.items_truncated = 4;
    let mut disk = Fake::default();
    for n in ["m", "p", "u", "x"] {
        disk.0.insert(p("to").join(n), f.clone());
    }
    let got = plan(&e, &[], &disk, &Bin::NoView, None);
    // what failed did nothing: it is not counted
    assert_eq!(
        skips(&got),
        [Some(Why::Merged), Some(Why::Partial), Some(Why::NoIdentity)]
    );
    assert_eq!(got.unnamed, 4);
}

#[test]
fn journal_undo_a_new_folder_and_file_only_while_empty() {
    for (op, empty, full) in [
        (Op::Mkdir, folder(1, true), folder(1, false)),
        (Op::NewFile, file(1, 0), file(1, 3)),
    ] {
        let e = record(op, vec![item("새 것", &empty)]);
        let mut disk = Fake::default();
        disk.0.insert(p("to").join("새 것"), empty);
        assert_eq!(planned(&e, &disk), [None], "{op:?}");
        disk.0.insert(p("to").join("새 것"), full);
        assert_eq!(planned(&e, &disk), [Some(Why::NotEmpty)], "{op:?}");
    }
}

fn renamed(op: Op, pairs: &[(&str, &str, u64)]) -> (Entry, Fake) {
    let mut disk = Fake::default();
    let items = pairs
        .iter()
        .map(|(old, new, ino)| {
            let f = file(*ino, 1);
            disk.0.insert(p("from").join(new), f.clone());
            let mut i = item(old, &f);
            i.to = Some(Stored::of(new));
            i
        })
        .collect();
    (record(op, items), disk)
}

#[test]
fn journal_undo_a_swap_may_use_the_names_it_frees() {
    let (e, mut disk) = renamed(Op::BatchRename, &[("a", "b", 1), ("b", "a", 2)]);
    assert_eq!(planned(&e, &disk), [None, None]);
    // one of them is another file now: the other's old name stays taken
    disk.0.insert(p("from").join("b"), file(7, 1));
    assert_eq!(planned(&e, &disk), [Some(Why::OtherFile), Some(Why::Taken)]);
    let (e, disk) = renamed(Op::BatchRename, &[("a", "b", 1), ("b", "c", 2)]);
    assert_eq!(planned(&e, &disk), [None, None], "a chain");
}

#[test]
fn journal_undo_a_change_of_case_is_not_in_its_own_way() {
    let (e, mut disk) = renamed(Op::Rename, &[("A.txt", "a.txt", 1)]);
    // a drive that ignores case shows it under both
    disk.0.insert(p("from").join("A.txt"), file(1, 1));
    assert_eq!(planned(&e, &disk), [None]);
    disk.0.insert(p("from").join("A.txt"), file(2, 1));
    assert_eq!(planned(&e, &disk), [Some(Why::Taken)]);
}

#[test]
fn journal_undo_only_what_the_preview_said() {
    let (e, disk) = renamed(Op::BatchRename, &[("a", "b", 1), ("c", "d", 2)]);
    let only = HashSet::from([1]);
    let got = plan(&e, &[], &disk, &Bin::NoView, Some(&only));
    assert_eq!(skips(&got), [Some(Why::ChangedSince), None]);
}

#[test]
fn journal_undo_a_later_record_of_the_same_file_is_told() {
    let f = file(1, 5);
    let e = record(Op::Move, vec![item("a", &f), item("b", &f)]);
    let mut later = record(Op::Trash, vec![item("a", &f)]);
    later.src = Some(Place::new(None, &p("to")));
    let got = plan(&e, &[later.clone()], &Fake::default(), &Bin::NoView, None);
    assert_eq!(
        got.rows.iter().map(|r| r.later).collect::<Vec<_>>(),
        [true, false]
    );
    // the folder it is in was moved away
    let mut away = record(Op::Move, vec![item("to", &folder(3, false))]);
    away.src = Some(Place::new(None, &p("")));
    let got = plan(&e, &[away], &Fake::default(), &Bin::NoView, None);
    assert!(got.rows.iter().all(|r| r.later));
    // one that was undone again does not count
    later.undone.done = vec![p("to").join("a")];
    let got = plan(&e, &[later], &Fake::default(), &Bin::NoView, None);
    assert!(got.rows.iter().all(|r| !r.later));
}

fn trashed(disk_has: bool, listed_time: i64) -> (Entry, Fake, Vec<TrashItem>) {
    let mut i = item("a b", &file(1, 5));
    i.trash_id = Some(Stored::of("id1"));
    i.trashed_at = Some(100);
    let e = record(Op::Trash, vec![i]);
    let mut disk = Fake::default();
    if disk_has {
        disk.0.insert(p("from").join("a b"), file(9, 1));
    }
    let list = vec![TrashItem {
        id: "id1".into(),
        name: "a b".into(),
        original_parent: p("from"),
        time_deleted: listed_time,
    }];
    (e, disk, list)
}

#[test]
fn journal_undo_a_trash_needs_its_entry_and_a_free_place() {
    let got = |e: &Entry, disk: &Fake, bin: Bin| skips(&plan(e, &[], disk, &bin, None));
    let (e, disk, list) = trashed(false, 100);
    assert_eq!(got(&e, &disk, Bin::Listed(&list)), [None]);
    assert_eq!(got(&e, &disk, Bin::Listed(&[])), [Some(Why::TrashGone)]);
    assert_eq!(got(&e, &disk, Bin::NoView), [Some(Why::UseFinder)]);
    assert_eq!(
        got(&e, &disk, Bin::Unreadable("no".into())),
        [Some(Why::Unreadable("no".into()))]
    );
    // the same id for another deletion
    let (e, disk, list) = trashed(false, 101);
    assert_eq!(got(&e, &disk, Bin::Listed(&list)), [Some(Why::TrashGone)]);
    let (e, disk, list) = trashed(true, 100);
    assert_eq!(got(&e, &disk, Bin::Listed(&list)), [Some(Why::Taken)]);
    let (mut e, disk, list) = trashed(false, 100);
    e.items[0].trash_id = None;
    assert_eq!(
        got(&e, &disk, Bin::Listed(&list)),
        [Some(Why::NoTrashEntry)]
    );
}

#[test]
fn journal_undo_the_states_of_the_list() {
    let f = file(1, 1);
    let can = record(Op::Move, vec![item("a", &f), item("b", &f)]);
    assert_eq!(state(&can, true), State::CanUndo);
    let mut e = can.clone();
    e.items[1].merged = true;
    assert_eq!(state(&e, true), State::Partly);
    let mut e = can.clone();
    e.items_truncated = 1;
    assert_eq!(state(&e, true), State::Partly);
    let mut e = can.clone();
    e.undone.done = vec![p("from").join("a")];
    assert_eq!(state(&e, true), State::PartlyUndone);
    e.undone.done.push(p("from").join("b"));
    assert_eq!(state(&e, true), State::Undone);
    assert_eq!(
        state(&record(Op::Copy, vec![item("a", &f)]), true),
        State::Cannot
    );
    let mut e = can.clone();
    e.items.iter_mut().for_each(|i| i.merged = true);
    assert_eq!(state(&e, true), State::Cannot);
    let (bin, _, _) = trashed(false, 100);
    assert_eq!(state(&bin, true), State::CanUndo);
    assert_eq!(state(&bin, false), State::Cannot);
}

/// What did not get to its end is recorded as partly done, every item of it: a
/// job hdir did not wait for, or a batch rename that stopped, which leaves a
/// file under a temporary name. None of it is undone.
#[test]
fn journal_undo_skips_what_did_not_get_to_its_end() {
    let found = file(1, 1);
    let mut unheard = Item::new("a", Some("hdir ended"));
    unheard.result = PARTIAL.to_string();
    let e = record(Op::Move, vec![unheard]);
    assert_eq!(state(&e, true), State::Cannot);
    assert_eq!(planned(&e, &Fake::default()), [Some(Why::Partial)]);

    let mut half = item("a", &found);
    half.result = PARTIAL.to_string();
    half.to = Some(Stored::of(".hdir-rename-a.tmp"));
    let e = record(Op::BatchRename, vec![half]);
    let disk = Fake(HashMap::from([(
        p("from").join(".hdir-rename-a.tmp"),
        found,
    )]));
    assert_eq!(state(&e, true), State::Cannot);
    assert_eq!(planned(&e, &disk), [Some(Why::Partial)]);
}
