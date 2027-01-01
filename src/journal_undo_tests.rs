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
        mode: 0o644,
        owner: (500, 500),
        empty: len == 0,
        link: false,
        ctime: None,
    }
}

fn folder(ino: u64, empty: bool) -> Found {
    Found {
        id: Some((1, ino)),
        dir: true,
        file: false,
        len: 4096,
        mtime: Some(7),
        mode: 0o755,
        owner: (500, 500),
        empty,
        link: false,
        ctime: None,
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
    assert_eq!(cannot(&record(Op::Copy, one())), None);
    assert_eq!(cannot(&record(Op::Delete, one())), Some(Cannot::Permanent));
    let mut remote = record(Op::Move, one());
    remote.dst = Some(Place::new(Some("서버"), &p("to")));
    assert_eq!(cannot(&remote), Some(Cannot::Server));
    let mut done = record(Op::Move, one());
    done.undone.add(p("from").join("a"));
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
    later.undone.add(p("to").join("a"));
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
    e.undone.add(p("from").join("a"));
    assert_eq!(state(&e, true), State::PartlyUndone);
    e.undone.add(p("from").join("b"));
    assert_eq!(state(&e, true), State::Undone);
    assert_eq!(
        state(&record(Op::Copy, vec![item("a", &f)]), true),
        State::CanUndo
    );
    let mut e = can.clone();
    e.items.iter_mut().for_each(|i| i.merged = true);
    assert_eq!(state(&e, true), State::Cannot);
    let (bin, _, _) = trashed(false, 100);
    assert_eq!(state(&bin, true), State::CanUndo);
    // no list of the trash here: the system's trash alone can
    assert_eq!(state(&bin, false), State::Finder);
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

/// A link to the folder `target` at `l`: a junction on Windows, which needs no
/// privilege.
fn link_dir(l: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, l).unwrap();
    #[cfg(windows)]
    {
        let o = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(l)
            .arg(target)
            .output()
            .unwrap();
        assert!(o.status.success(), "mklink /J: {o:?}");
    }
}

/// A move of `a b` out of `from` below `root`, as it lies on the disk now.
fn real_move(root: &Path, from: &Path, names: &[&str]) -> Entry {
    let to = root.join("to");
    std::fs::create_dir_all(&to).unwrap();
    let mut e = Entry::new(Op::Move);
    e.src = Some(Place::new(None, from));
    e.dst = Some(Place::new(None, &to));
    for name in names {
        std::fs::write(to.join(name), format!("moved {name}")).unwrap();
        let mut item = Item::new(*name, None);
        crate::journal::look_at(&mut item, &to.join(name));
        e.items.push(item);
    }
    e
}

#[test]
fn journal_undo_a_parent_that_became_a_link_is_not_moved_into() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("sub")).unwrap();
    // the folder itself, and one further up
    for from in [root.join("from"), root.join("from").join("sub")] {
        let e = real_move(&root, &from, &["a b"]);
        link_dir(&root.join("from"), &elsewhere);
        let store = crate::trash::FakeTrash::new();
        let got = plan_now(&e, &[], &RealDisk, &store, None);
        assert_eq!(skips(&got), [Some(Why::LinkParent)], "{from:?}");
        let ran = run(
            &e,
            &HashSet::from([0]),
            &store,
            &Watch::default(),
            Told::default(),
        );
        assert!(ran.done.is_empty(), "{ran:?}");
        assert!(root.join("to").join("a b").exists());
        assert!(!elsewhere.join("a b").exists() && !elsewhere.join("sub/a b").exists());
        #[cfg(unix)]
        std::fs::remove_file(root.join("from")).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(root.join("from")).unwrap();
    }
}

#[test]
fn journal_undo_lists_the_folders_it_has_to_make() {
    let f = file(1, 5);
    let mut e = record(Op::Move, vec![item("a", &f)]);
    e.src = Some(Place::new(None, &p("from").join("x").join("y")));
    let mut disk = Fake::default();
    disk.0.insert(p("to").join("a"), f);
    disk.0.insert(p(""), folder(8, false));
    disk.0.insert(p("from"), folder(9, false));
    let got = plan(&e, &[], &disk, &Bin::NoView, None);
    assert_eq!(skips(&got), [None]);
    assert_eq!(
        got.rows[0].make,
        [p("from").join("x"), p("from").join("x").join("y")]
    );
}

/// The real disk, but for `gone`, which is there only the first time.
struct Once {
    gone: PathBuf,
    seen: std::cell::Cell<usize>,
}

impl Disk for Once {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        if path == self.gone {
            self.seen.set(self.seen.get() + 1);
            if self.seen.get() > 1 {
                return Ok(None);
            }
        }
        RealDisk.look(path)
    }
}

#[test]
fn journal_undo_run_looks_at_each_item_again() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let from = root.join("from");
    std::fs::create_dir(&from).unwrap();
    let e = real_move(&root, &from, &["a", "b"]);
    let disk = Once {
        gone: root.join("to").join("b"),
        seen: Default::default(),
    };
    let store = crate::trash::FakeTrash::new();
    let (go, watch) = (HashSet::from([0, 1]), Watch::default());
    let ran = run_counted(&e, &go, &store, &watch, Told::default(), &disk);
    assert_eq!(ran.done, [from.join("a")], "{ran:?}");
    assert_eq!(ran.skipped.len(), 1);
    assert!(root.join("to").join("b").exists() && !from.join("b").exists());
}

#[test]
fn journal_undo_another_inode_with_the_same_size_and_time_is_left() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let from = root.join("from");
    std::fs::create_dir(&from).unwrap();
    let e = real_move(&root, &from, &["a"]);
    let there = root.join("to").join("a");
    let at = std::fs::metadata(&there).unwrap().modified().unwrap();
    // made while the old one is still there, so it has a number of its own
    let new = root.join("to").join("new");
    std::fs::write(&new, "other a").unwrap();
    let f = std::fs::File::options().write(true).open(&new).unwrap();
    f.set_modified(at).unwrap();
    drop(f);
    std::fs::rename(&new, &there).unwrap();
    let store = crate::trash::FakeTrash::new();
    let got = plan_now(&e, &[], &RealDisk, &store, None);
    assert_eq!(skips(&got), [Some(Why::OtherFile)]);
}

/// hdir killed after it moved and before it wrote the line.
#[test]
fn journal_undo_after_a_kill_there_is_nothing_left() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let from = root.join("from");
    std::fs::create_dir(&from).unwrap();
    let e = real_move(&root, &from, &["a"]);
    let store = crate::trash::FakeTrash::new();
    let go = HashSet::from([0]);
    assert_eq!(
        run(&e, &go, &store, &Watch::default(), Told::default())
            .done
            .len(),
        1
    );
    // the record says nothing of it
    let got = plan_now(&e, &[], &RealDisk, &store, None);
    assert_eq!(skips(&got), [Some(Why::Gone)]);
    let again = run(&e, &go, &store, &Watch::default(), Told::default());
    assert!(again.done.is_empty(), "{again:?}");
    assert_eq!(std::fs::read_to_string(from.join("a")).unwrap(), "moved a");
}

#[test]
fn journal_undo_a_cancel_is_not_a_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let from = root.join("from");
    std::fs::create_dir(&from).unwrap();
    let e = real_move(&root, &from, &["a", "b"]);
    let store = crate::trash::FakeTrash::new();
    let watch = Watch::default();
    watch.cancel();
    let go = HashSet::from([0, 1]);
    let ran = run(&e, &go, &store, &watch, Told::default());
    assert_eq!((ran.cancelled, ran.skipped.len()), (2, 0), "{ran:?}");
}

#[test]
fn journal_undo_a_name_left_half_way_is_kept() {
    let row = |was: &str, now: &str| Row {
        index: 0,
        name: was.to_string(),
        now: p(now),
        was: p(was),
        skip: None,
        later: false,
        size: None,
        make: Vec::new(),
        source_gone: false,
        value: None,
    };
    let (a, b) = (row("a", "A"), row("b", "B"));
    let moved = [(p("A"), p(".hdir-tmp-1-0-a")), (p("B"), p("b"))];
    let stuck = stuck_of(&[&a, &b], &moved);
    assert_eq!(stuck, [(p("a"), p(".hdir-tmp-1-0-a"))]);
    let ran = Ran {
        done: vec![p("b")],
        stuck,
        ..Ran::default()
    };
    let items = ran.items();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].result, crate::journal::FAILED);
    assert_eq!(items[1].at, Some(Stored::of(p(".hdir-tmp-1-0-a"))));
}

/// A recipe's run: commands and services, on a server, whose copies have
/// records of their own. Nothing of it is undone from here.
#[test]
fn journal_undo_a_recipe_run_cannot_be_undone() {
    let mut step = Item::new("run_here", None);
    step.step = Some(1);
    step.no_undo = true;
    let mut e = Entry::new(Op::Recipe);
    e.title = Some(Stored::of("배포"));
    e.dst = Some(Place::new(Some("web-1"), Path::new("")));
    e.items = vec![step, Item::new("check", None)];
    assert_eq!(cannot(&e), Some(Cannot::Recipe));
    assert_eq!(state(&e, true), State::Cannot);
    assert_eq!(state(&e, false), State::Cannot);
}

/// [`Fake`] that also says what folders hold.
#[derive(Default)]
struct Counted(Fake, HashMap<PathBuf, (u64, u64)>);

impl Disk for Counted {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        self.0.look(path)
    }

    fn count(&self, path: &Path, _: &dyn Fn() -> bool) -> io::Result<(u64, u64)> {
        let held = self.1.get(path).copied();
        held.ok_or_else(|| io::ErrorKind::PermissionDenied.into())
    }
}

#[test]
fn journal_undo_a_copy_goes_unless_it_replaced_merged_or_changed() {
    let f = file(1, 5);
    let mut replaced = item("r", &f);
    replaced.overwritten = true;
    let mut merged = item("m", &folder(2, false));
    merged.merged = true;
    let e = record(Op::Copy, vec![item("a b", &f), replaced, merged]);
    assert_eq!(cannot(&e), None);
    let mut disk = Fake::default();
    for n in ["a b", "r", "m"] {
        disk.0.insert(p("to").join(n), f.clone());
    }
    assert_eq!(
        planned(&e, &disk),
        [None, Some(Why::Overwritten), Some(Why::Merged)]
    );
    let got = plan(&e, &[], &disk, &Bin::NoView, None);
    assert_eq!(got.rows[0].now, p("to").join("a b"));
    disk.0.insert(p("to").join("a b"), file(1, 6));
    assert_eq!(planned(&e, &disk)[0], Some(Why::Changed));
    disk.0.insert(p("to").join("a b"), file(2, 5));
    assert_eq!(planned(&e, &disk)[0], Some(Why::OtherFile));
}

#[test]
fn journal_undo_a_copied_folder_is_counted_again() {
    let dir = folder(3, false);
    let mut counted = item("d", &dir);
    (counted.files, counted.bytes) = (Some(2), Some(10));
    let at = p("to").join("d");
    let mut disk = Counted::default();
    disk.0.0.insert(at.clone(), dir.clone());
    let e = record(Op::Copy, vec![counted]);
    let why = |disk: &Counted| skips(&plan(&e, &[], disk, &Bin::NoView, None));
    disk.1.insert(at.clone(), (2, 10));
    assert_eq!(why(&disk), [None]);
    let got = plan(&e, &[], &disk, &Bin::NoView, None);
    assert_eq!(got.rows[0].size, Some(10), "the folder's size is known");
    for held in [(3, 10), (2, 11), (1, 10)] {
        disk.1.insert(at.clone(), held);
        assert_eq!(why(&disk), [Some(Why::MaybeChanged)], "{held:?}");
    }
    // one that was never counted is not taken on its word
    let never = record(Op::Copy, vec![item("d", &dir)]);
    disk.1.insert(at.clone(), (2, 10));
    assert_eq!(
        skips(&plan(&never, &[], &disk, &Bin::NoView, None)),
        [Some(Why::MaybeChanged)]
    );
    // nor one that cannot be counted now
    disk.1.clear();
    assert!(matches!(why(&disk)[..], [Some(Why::Unreadable(_))]));
}

#[test]
fn journal_undo_a_copy_never_takes_its_own_source() {
    let f = file(1, 5);
    let mut e = record(Op::Copy, vec![item("a", &f)]);
    let mut disk = Fake::default();
    // the destination is the source, as it is written and by another way
    e.dst = e.src.clone();
    disk.0.insert(p("from").join("a"), f.clone());
    assert_eq!(planned(&e, &disk), [Some(Why::SameAsSource)]);
    e.dst = Some(Place::new(None, &p("to")));
    disk.0.insert(p("to").join("a"), f);
    assert_eq!(planned(&e, &disk), [Some(Why::SameAsSource)]);
}

#[test]
fn journal_undo_a_download_can_be_undone_and_an_upload_not() {
    let one = || vec![item("a", &file(1, 1))];
    let mut down = record(Op::Copy, one());
    down.src = Some(Place::new(Some("서버"), &p("srv")));
    assert_eq!(cannot(&down), None);
    assert_eq!(state(&down, true), State::CanUndo);
    let mut up = record(Op::Copy, one());
    up.dst = Some(Place::new(Some("서버"), &p("srv")));
    // (HDIR-585: an upload that knows its file can remove it)
    assert_eq!(cannot(&up), None);
    up.items[0].ino = None;
    assert_eq!(cannot(&up), Some(Cannot::Server));
    let mut replaced = one();
    replaced[0].overwritten = true;
    assert_eq!(state(&record(Op::Copy, replaced), true), State::Cannot);
}

#[test]
fn journal_undo_a_copy_below_a_link_is_left() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (to, away) = (root.join("to"), root.join("away"));
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join("a"), "x").unwrap();
    let mut e = Entry::new(Op::Copy);
    e.src = Some(Place::new(None, &root.join("from")));
    e.dst = Some(Place::new(None, &to));
    let mut copied = Item::new("a", None);
    crate::journal::look_at(&mut copied, &to.join("a"));
    e.items = vec![copied];
    let now = |e: &Entry| skips(&plan(e, &[], &RealDisk, &Bin::NoView, None));
    assert_eq!(now(&e), [None]);
    // the same file, now reached through a link
    std::fs::rename(&to, &away).unwrap();
    link_dir(&to, &away);
    assert_eq!(now(&e), [Some(Why::LinkParent)]);
}

/// A record of a change of permissions of the file `a` in `from`.
fn changed_mode(found: &Found) -> Entry {
    let mut i = item("a", found);
    (i.mode_was, i.mode_now) = (Some(0o600), Some(found.mode));
    record(Op::Chmod, vec![i])
}

#[test]
fn journal_undo_a_mode_goes_back_only_while_it_is_the_new_one() {
    let f = file(1, 5);
    let e = changed_mode(&f);
    assert_eq!((cannot(&e), state(&e, true)), (None, State::CanUndo));
    let at = p("from").join("a");
    let mut disk = Fake::default();
    assert_eq!(planned(&e, &disk), [Some(Why::Gone)]);
    // its content may have changed: that is no matter of its permissions
    disk.0.insert(
        at.clone(),
        Found {
            len: 9,
            mtime: Some(99),
            ..f.clone()
        },
    );
    assert_eq!(planned(&e, &disk), [None]);
    let mode = 0o700;
    disk.0.insert(at.clone(), Found { mode, ..f.clone() });
    assert_eq!(planned(&e, &disk), [Some(Why::Changed)]);
    disk.0.insert(at, file(2, 5));
    assert_eq!(planned(&e, &disk), [Some(Why::OtherFile)]);
}

/// [`Fake`] of one who is not root.
struct NotRoot(Fake);

impl Disk for NotRoot {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        self.0.look(path)
    }

    fn may_give(&self, was: u32, now: u32) -> bool {
        was == now
    }
}

#[test]
fn journal_undo_an_owner_goes_back_where_it_may_be_given() {
    let f = file(1, 5);
    let changed = |was: (u32, u32)| {
        let mut i = item("a", &f);
        (i.owner_was, i.owner_now) = (Some(was), Some(f.owner));
        record(Op::Chown, vec![i])
    };
    let mut disk = NotRoot(Fake::default());
    disk.0.0.insert(p("from").join("a"), f.clone());
    let why = |e: &Entry, disk: &NotRoot| skips(&plan(e, &[], disk, &Bin::NoView, None));
    // the group alone, and the user too
    assert_eq!(why(&changed((500, 20)), &disk), [None]);
    assert_eq!(why(&changed((0, 500)), &disk), [Some(Why::NeedsRoot)]);
    let owner = (500, 7);
    disk.0
        .0
        .insert(p("from").join("a"), Found { owner, ..f.clone() });
    assert_eq!(why(&changed((500, 20)), &disk), [Some(Why::Changed)]);
}

#[test]
fn journal_undo_below_a_folder_the_old_values_are_not_known() {
    let mut e = changed_mode(&folder(1, false));
    e.items[0].recursive = true;
    assert_eq!(cannot(&e), Some(Cannot::Recursive));
    assert_eq!(state(&e, true), State::Cannot);
    assert!(
        Cannot::Recursive
            .text()
            .contains("하위 항목의 이전 값을 모름")
    );
    // a file beside such a folder still goes back
    let f = file(2, 1);
    e.items.push(changed_mode(&f).items.remove(0));
    e.items[1].name = Stored::of("b");
    assert_eq!(cannot(&e), None);
    assert_eq!(state(&e, true), State::Partly);
    let mut disk = Fake::default();
    disk.0.insert(p("from").join("a"), folder(1, false));
    disk.0.insert(p("from").join("b"), f);
    assert_eq!(planned(&e, &disk), [Some(Why::Recursive), None]);
}

#[test]
fn journal_undo_a_server_change_and_a_purge_cannot() {
    // (HDIR-585: one server only, and only what can be looked at there)
    for (op, server) in [
        (Op::Rename, true),
        (Op::Mkdir, true),
        (Op::NewFile, true),
        (Op::Chmod, true),
        (Op::Chown, true),
        (Op::Copy, false),
        (Op::Move, false),
        (Op::BatchRename, false),
        (Op::Trash, false),
        (Op::Restore, false),
    ] {
        let mut e = changed_mode(&file(1, 1));
        e.op = op;
        let there = Some(Place::new(Some("서버"), &p("srv")));
        match op {
            Op::Mkdir | Op::NewFile => (e.src, e.dst) = (None, there),
            // (between two servers; an upload is looked at elsewhere)
            Op::Copy => {
                e.src = Some(Place::new(Some("딴"), &p("srv")));
                e.dst = there;
            }
            _ => e.src = there,
        }
        let want = (!server).then_some(Cannot::Server);
        assert_eq!(cannot(&e), want, "{op:?}");
        assert_eq!(server_host(&e), server.then_some("서버"), "{op:?}");
        // two places, never
        if server {
            e.src = Some(Place::new(Some("서버"), &p("srv")));
            e.dst = Some(Place::new(Some("서버"), &p("srv")));
            assert_eq!(cannot(&e), Some(Cannot::Server), "{op:?}");
        }
    }
    // without an identity, as any record without one
    let mut e = changed_mode(&file(1, 1));
    e.src = Some(Place::new(Some("서버"), &p("srv")));
    (e.items[0].dev, e.items[0].ino) = (None, None);
    assert_eq!(state(&e, true), State::Cannot);
    let purged = record(Op::Purge, vec![Item::new("a", None)]);
    assert_eq!(cannot(&purged), Some(Cannot::Permanent));
    assert_eq!(state(&purged, true), State::Cannot);
}

#[test]
fn journal_undo_a_restore_goes_back_to_the_trash_while_it_is_the_same() {
    let f = file(1, 5);
    let e = record(Op::Restore, vec![item("a b", &f)]);
    assert_eq!((cannot(&e), state(&e, true)), (None, State::CanUndo));
    let at = p("from").join("a b");
    let mut disk = Fake::default();
    assert_eq!(planned(&e, &disk), [Some(Why::Gone)]);
    disk.0.insert(at.clone(), f.clone());
    assert_eq!(planned(&e, &disk), [None]);
    disk.0.insert(at, file(1, 6));
    assert_eq!(planned(&e, &disk), [Some(Why::Changed)]);
}

#[test]
fn journal_undo_running_a_download_undo_trashes_the_copy_here() {
    let tmp = tempfile::tempdir().unwrap();
    let to = tmp.path().canonicalize().unwrap();
    std::fs::write(to.join("받은 it's"), "x").unwrap();
    let mut e = Entry::new(Op::Copy);
    e.src = Some(Place::new(Some("서버"), Path::new("/srv")));
    e.dst = Some(Place::new(None, &to));
    let mut got = Item::new("받은 it's", None);
    crate::journal::look_at(&mut got, &to.join("받은 it's"));
    e.items = vec![got];
    let store = crate::trash::FakeTrash::new();
    let ran = run(
        &e,
        &HashSet::from([0]),
        &store,
        &Watch::default(),
        Told::default(),
    );
    assert_eq!((ran.done.len(), ran.skipped.len()), (1, 0), "{ran:?}");
    assert!(!to.join("받은 it's").exists());
    assert_eq!(store.count(), 1);
}

#[test]
fn journal_undo_a_restored_folder_is_counted_again() {
    let dir = folder(3, false);
    let mut counted = item("d", &dir);
    (counted.files, counted.bytes) = (Some(2), Some(10));
    let at = p("from").join("d");
    let mut disk = Counted::default();
    disk.0.0.insert(at.clone(), dir.clone());
    let e = record(Op::Restore, vec![counted]);
    let why = |disk: &Counted, e: &Entry| skips(&plan(e, &[], disk, &Bin::NoView, None));
    disk.1.insert(at.clone(), (2, 10));
    assert_eq!(why(&disk, &e), [None]);
    disk.1.insert(at, (3, 10));
    assert_eq!(why(&disk, &e), [Some(Why::MaybeChanged)]);
    // without counts it cannot be told
    let old = record(Op::Restore, vec![item("d", &dir)]);
    assert_eq!(why(&disk, &old), [Some(Why::MaybeChanged)]);
}

/// A copied or restored folder that was never counted is not said to be one
/// that can be undone.
#[test]
fn journal_undo_the_list_says_what_the_preview_will_of_uncounted_folders() {
    for op in [Op::Copy, Op::Restore] {
        let mut e = record(op, vec![item("d", &folder(3, false))]);
        assert_eq!(state(&e, true), State::Cannot, "{op:?}");
        e.items.push(item("f", &file(4, 1)));
        assert_eq!(state(&e, true), State::Partly, "{op:?}");
        (e.items[0].files, e.items[0].bytes) = (Some(0), Some(0));
        assert_eq!(state(&e, true), State::CanUndo, "{op:?}");
    }
}

#[test]
fn journal_undo_an_old_download_may_have_replaced_a_file() {
    let f = file(1, 5);
    let mut e = record(Op::Copy, vec![item("a b", &f)]);
    e.src = Some(Place::new(Some("서버"), &p("srv")));
    let mut disk = Fake::default();
    disk.0.insert(p("to").join("a b"), f.clone());
    assert_eq!(planned(&e, &disk), [None]);
    // as an older version wrote it
    let mut line = serde_json::to_value(&e).unwrap();
    line.as_object_mut().unwrap().remove("knows_replaced");
    let old: Entry = serde_json::from_value(line).unwrap();
    assert_eq!(planned(&old, &disk), [Some(Why::ReplaceUnknown)]);
    assert_eq!(state(&old, true), State::Cannot);
    // a copy made here always said so
    let mut here = old.clone();
    here.src = Some(Place::new(None, &p("from")));
    assert_eq!(planned(&here, &disk), [None]);
}

/// A folder that is another one by the time it is counted.
struct Moving {
    at: PathBuf,
    before: Found,
    after: Found,
    counted: std::cell::Cell<bool>,
}

impl Disk for Moving {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        let now = match self.counted.get() {
            true => &self.after,
            false => &self.before,
        };
        Ok((path == self.at).then(|| now.clone()))
    }

    fn folder(&self, _: &Path) -> io::Result<Option<bool>> {
        Ok(Some(false))
    }

    fn count(&self, _: &Path, _: &dyn Fn() -> bool) -> io::Result<(u64, u64)> {
        self.counted.set(true);
        Ok((1, 1))
    }
}

#[test]
fn journal_undo_a_folder_that_changed_while_counted_is_left() {
    let before = folder(3, false);
    let mut counted = item("d", &before);
    (counted.files, counted.bytes) = (Some(1), Some(1));
    let e = record(Op::Copy, vec![counted]);
    let later = Found {
        mtime: before.mtime.map(|t| t + 1),
        ..before.clone()
    };
    for after in [folder(9, false), later] {
        let disk = Moving {
            at: p("to").join("d"),
            before: before.clone(),
            after,
            counted: Default::default(),
        };
        let got = skips(&plan(&e, &[], &disk, &Bin::NoView, None));
        assert_eq!(got, [Some(Why::MaybeChanged)]);
    }
}

#[test]
fn journal_undo_setid_bits_only_while_nothing_changed() {
    let mut found = file(1, 5);
    (found.mode, found.ctime) = (0o755, Some(900));
    let mut it = item("a", &found);
    (it.mode_was, it.mode_now) = (Some(0o4755), Some(0o755));
    it.ctime = found.ctime;
    let e = record(Op::Chmod, vec![it]);
    let why = |found: &Found| {
        let mut disk = Fake::default();
        disk.0.insert(p("from").join("a"), found.clone());
        planned(&e, &disk)[0].clone()
    };
    assert_eq!(why(&found), None);
    let written = Found {
        mtime: found.mtime.map(|t| t + 1),
        ..found.clone()
    };
    let touched = Found {
        ctime: Some(901),
        ..found.clone()
    };
    assert_eq!(why(&written), Some(Why::SetId));
    assert_eq!(why(&touched), Some(Why::SetId));
    // other bits go back all the same
    let mut plain = e.clone();
    plain.items[0].mode_was = Some(0o700);
    let mut disk = Fake::default();
    disk.0.insert(p("from").join("a"), touched);
    assert_eq!(planned(&plain, &disk), [None]);
}

/// The real disk, counting how often a folder is walked.
#[derive(Default)]
struct Walks(std::cell::Cell<usize>);

impl Disk for Walks {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        RealDisk.look(path)
    }

    fn count(&self, path: &Path, stop: &dyn Fn() -> bool) -> io::Result<(u64, u64)> {
        self.0.set(self.0.get() + 1);
        RealDisk.count(path, stop)
    }
}

#[test]
fn journal_undo_run_walks_a_folder_again_only_when_it_changed() {
    for (changed, walks) in [(false, 0), (true, 1)] {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::platform::canonicalize(tmp.path()).unwrap();
        let to = root.join("복사 it's");
        std::fs::create_dir_all(to.join("d")).unwrap();
        std::fs::write(to.join("d").join("x"), "x").unwrap();
        let mut e = Entry::new(Op::Copy);
        e.src = Some(Place::new(None, &root));
        e.dst = Some(Place::new(None, &to));
        let mut got = Item::new("d", None);
        crate::journal::look_at(&mut got, &to.join("d"));
        (got.files, got.bytes) = (Some(1), Some(1));
        e.items = vec![got];
        let store = crate::trash::FakeTrash::new();
        let disk = Walks::default();
        let mut plan = plan_now(&e, &[], &disk, &store, None);
        assert_eq!((skips(&plan), disk.0.get()), (vec![None], 1));
        if changed {
            // as one counted when the folder was modified at another time
            for (stamp, _) in plan.counted.values_mut() {
                stamp.1 = stamp.1.map(|t| t - 1);
            }
        }
        disk.0.set(0);
        let go = HashSet::from([0]);
        let ran = run_counted(&e, &go, &store, &Watch::default(), plan.told(), &disk);
        assert_eq!(ran.done.len(), 1, "{ran:?}");
        assert_eq!(disk.0.get(), walks, "changed: {changed}");
    }
}

/// A record of a copy of `names` from `from` to `to`, in `root`.
fn real_copy(root: &Path, names: &[String]) -> Entry {
    let (from, to) = (root.join("from"), root.join("복사 it's"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    let mut e = Entry::new(Op::Copy);
    e.src = Some(Place::new(None, &from));
    e.dst = Some(Place::new(None, &to));
    for name in names {
        for dir in [&from, &to] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let mut got = Item::new(name, None);
        crate::journal::look_at(&mut got, &to.join(name));
        e.items.push(got);
    }
    e
}

/// Where a call is slow, one is made for many items; each is looked at right
/// before its own batch, and a cancel lets no other begin.
#[test]
fn journal_undo_goes_to_the_trash_in_batches_that_can_be_cancelled() {
    use std::sync::atomic::Ordering;
    let names: Vec<String> = (0..7).map(|n| format!("a b{n}")).collect();
    let go: HashSet<usize> = (0..7).collect();
    for (cancel_at, calls, done, cancelled) in
        [(None, vec![3, 3, 1], 7, 0), (Some(1), vec![3], 3, 4)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::platform::canonicalize(tmp.path()).unwrap();
        let e = real_copy(&root, &names);
        let store = crate::trash::FakeTrash::new();
        store.batch.store(3, Ordering::SeqCst);
        *store.cancel_at.lock().unwrap() = cancel_at;
        let ran = run(&e, &go, &store, &Watch::default(), Told::default());
        assert_eq!(*store.delete_calls.lock().unwrap(), calls);
        assert_eq!(
            (ran.done.len(), ran.cancelled, ran.skipped.len()),
            (done, cancelled, 0),
            "{ran:?}"
        );
        assert_eq!(ran.gone.len(), done);
        assert_eq!(store.count(), done);
    }
}

#[test]
fn journal_undo_an_item_the_trash_says_nothing_of_is_not_done() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let e = real_copy(&root, &["a".to_string(), "b".to_string()]);
    let store = crate::trash::FakeTrash::new();
    store.batch.store(50, std::sync::atomic::Ordering::SeqCst);
    *store.silent.lock().unwrap() = e.current(&e.items[0]);
    let go = HashSet::from([0, 1]);
    let ran = run(&e, &go, &store, &Watch::default(), Told::default());
    assert_eq!(ran.done, [root.join("from").join("b")], "{ran:?}");
    assert_eq!(ran.skipped.len(), 1);
    assert!(ran.skipped[0].1.contains("결과 없음"), "{ran:?}");
}

/// The copy may be the last one: that is said, and one whose source went
/// after it was said stays.
#[test]
fn journal_undo_a_copy_without_its_source_goes_only_when_that_was_said() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let e = real_copy(&root, &["a".to_string(), "b".to_string()]);
    let store = crate::trash::FakeTrash::new();
    std::fs::remove_file(root.join("from").join("a")).unwrap();
    let said = plan_now(&e, &[], &RealDisk, &store, None);
    let gone: Vec<bool> = said.rows.iter().map(|r| r.source_gone).collect();
    assert_eq!((skips(&said), gone), (vec![None, None], vec![true, false]));
    assert_eq!(said.told().gone, HashSet::from([0]));
    std::fs::remove_file(root.join("from").join("b")).unwrap();
    let go = HashSet::from([0, 1]);
    let ran = run(&e, &go, &store, &Watch::default(), said.told());
    assert_eq!(ran.done, [root.join("from").join("a")], "{ran:?}");
    let why = [("b".to_string(), "바뀜: 원본이 이제 없음".to_string())];
    assert_eq!(ran.skipped, why);
    assert!(root.join("복사 it's").join("b").exists());
}

/// The source of a download is on the server: not looked at, and not said to
/// be gone.
#[test]
fn journal_undo_a_download_does_not_look_for_its_source_here() {
    let f = file(1, 5);
    let mut e = record(Op::Copy, vec![item("a", &f)]);
    e.src = Some(Place::new(Some("서버"), &p("from")));
    let mut disk = Fake::default();
    disk.0.insert(p("to").join("a"), f);
    let got = plan(&e, &[], &disk, &Bin::NoView, None);
    assert_eq!((skips(&got), got.rows[0].source_gone), (vec![None], false));
}

#[test]
fn journal_undo_a_count_stops_when_asked() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a"), "x").unwrap();
    let stopped = RealDisk.count(tmp.path(), &|| true);
    assert_eq!(stopped.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(RealDisk.count(tmp.path(), &|| false).unwrap(), (1, 1));
}

/// The folder was opened first and then its file changed: closed first, the
/// file could not be reached any more.
#[cfg(unix)]
#[test]
fn journal_undo_a_file_gets_its_mode_back_before_its_folder() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let (dir, file) = (root.join("잠근 it's"), root.join("잠근 it's/a b"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(&file, "x").unwrap();
    let set = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    let see = crate::perm_journal::see;
    // in the order of a list with its folders open: the folder, its file
    set(&file, 0o644).unwrap();
    set(&dir, 0o600).unwrap();
    let dir_was = see(&dir);
    set(&dir, 0o700).unwrap();
    let file_was = see(&file);
    set(&file, 0o700).unwrap();
    let items = [
        (dir.clone(), dir_was, see(&dir)),
        (file.clone(), file_was, see(&file)),
    ];
    let ended = crate::perm_journal::Ended {
        failed: &[],
        cancelled: false,
    };
    let e = crate::perm_journal::draft(Op::Chmod, &items, false, Some(ended)).entry;
    assert_eq!(e.items.len(), 2);
    let store = crate::trash::FakeTrash::new();
    let ran = run(
        &e,
        &HashSet::from([0, 1]),
        &store,
        &Watch::default(),
        Told::default(),
    );
    let folder = mode(&dir);
    // (so that the temporary folder can be removed)
    set(&dir, 0o700).unwrap();
    assert_eq!((folder, mode(&file)), (0o600, 0o644), "{ran:?}");
    assert_eq!(ran.done.len(), 2);
}

#[cfg(unix)]
#[test]
fn journal_undo_a_mode_000_folder_can_be_given_back() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::platform::canonicalize(tmp.path()).unwrap();
    let dir = root.join("잠근 it's");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("x"), "x").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
    let slot = crate::perm_journal::Slot::default();
    let paths = [dir.clone()];
    crate::perm_journal::noted(&slot, Op::Chmod, &paths, false, || {
        let never = std::sync::atomic::AtomicBool::new(false);
        crate::perms::local_chmod(&paths, 0, false, &never)
    })
    .unwrap();
    let e = slot.lock().unwrap().take().unwrap().entry;
    let store = crate::trash::FakeTrash::new();
    let ran = run(
        &e,
        &HashSet::from([0]),
        &store,
        &Watch::default(),
        Told::default(),
    );
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;
    // (so that the temporary folder can be removed)
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!((ran.done.len(), mode), (1, 0o750), "{ran:?}");
}
