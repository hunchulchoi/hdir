//! HDIR-347: following moves, and two hdir sharing one favorites file.

use std::fs;

use super::*;

fn dir(p: &str) -> HotEntry {
    HotEntry::dir(p, None)
}

fn named(p: &str, l: &str) -> HotEntry {
    HotEntry::dir(p, Some(l))
}

fn list(items: Vec<HotEntry>) -> Hotlist {
    Hotlist::from_entries(items)
}

fn moves(pairs: &[(&str, &str)]) -> Moves {
    pairs
        .iter()
        .map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)))
        .collect()
}

#[test]
fn a_move_changes_the_folder_and_what_is_below_it_only() {
    let mut l = list(vec![
        named("/a/b", "B"),
        HotEntry::Separator,
        dir("/a/b/c d"),
        dir("/a/bc"),
        HotEntry::pair("/a/bc", "/a/b/한글", None),
    ]);
    assert!(l.retarget(&moves(&[("/a/b", "/x/y")])));
    let want = list(vec![
        named("/x/y", "B"),
        HotEntry::Separator,
        dir("/x/y/c d"),
        dir("/a/bc"),
        HotEntry::pair("/a/bc", "/x/y/한글", None),
    ]);
    assert_eq!(l, want);
    assert!(!l.retarget(&moves(&[("/a/b", "/z")])), "nothing left there");
    assert!(l.marks().contains(Path::new("/x/y")), "the marks follow");
}

#[test]
fn names_swapped_at_once_swap_the_favorites() {
    let mut l = list(vec![named("/d/a", "1"), named("/d/b", "2")]);
    assert!(l.retarget(&moves(&[("/d/a", "/d/b"), ("/d/b", "/d/a")])));
    assert_eq!(l, list(vec![named("/d/b", "1"), named("/d/a", "2")]));
}

#[test]
fn a_file_nobody_else_wrote_takes_our_list_as_it_is() {
    let base = list(vec![dir("/a"), HotEntry::Separator, dir("/b")]);
    let mut moved = base.clone();
    moved.move_by(2, -1);
    let mine = list(vec![named("/b", "B")]);
    for mine in [moved, mine] {
        assert_eq!(merge(&base, &mine, &base), mine);
    }
}

#[test]
fn both_additions_stay_with_labels_and_separators_in_order() {
    let base = list(vec![named("/a", "A"), HotEntry::Separator, dir("/b")]);
    let mut mine = base.clone();
    mine.add(Path::new("/mine"), Some("M"));
    let mut theirs = list(vec![
        named("/a", "A2"),
        dir("/theirs"),
        HotEntry::Separator,
        dir("/b"),
    ]);
    theirs.add(Path::new("/t2"), None);
    let want = list(vec![
        named("/a", "A2"),
        dir("/theirs"),
        HotEntry::Separator,
        dir("/b"),
        named("/mine", "M"),
        dir("/t2"),
    ]);
    assert_eq!(merge(&base, &mine, &theirs), want);
}

#[test]
fn a_removal_stays_removed_whoever_saves_later() {
    let base = list(vec![dir("/a"), dir("/b"), dir("/c")]);
    let mine = list(vec![dir("/a"), dir("/b"), named("/c", "C")]);
    let theirs = list(vec![dir("/a"), dir("/c")]);
    assert_eq!(
        merge(&base, &mine, &theirs),
        list(vec![dir("/a"), named("/c", "C")])
    );
    // the same when we reordered
    let mine = list(vec![dir("/c"), dir("/a"), dir("/b")]);
    assert_eq!(
        merge(&base, &mine, &theirs),
        list(vec![dir("/c"), dir("/a")])
    );
}

#[test]
fn our_move_goes_on_top_of_their_addition() {
    let base = list(vec![dir("/a"), dir("/b")]);
    let mine = list(vec![dir("/b"), dir("/a")]);
    let theirs = list(vec![dir("/a"), dir("/b"), dir("/new")]);
    assert_eq!(
        merge(&base, &mine, &theirs),
        list(vec![dir("/b"), dir("/new"), dir("/a")])
    );
}

/// One hdir: its list and what it keeps about the file.
#[derive(Default)]
struct One {
    list: Hotlist,
    sync: FavSync,
}

impl One {
    fn start(cfg: &Path) -> Self {
        One {
            list: places::load_favorites(Some(cfg)).0,
            sync: FavSync::default(),
        }
    }

    fn change(&mut self, cfg: &Path, edit: impl FnOnce(&mut Hotlist), moved: Moves) {
        let base = self.list.clone();
        self.list.retarget(&moved);
        edit(&mut self.list);
        self.sync.queue(Change {
            base,
            mine: self.list.clone(),
            moves: vec![moved],
        });
        let saved = self.sync.save(cfg, false, &mut |_| {}).unwrap();
        if let Some(s) = saved {
            self.list = s.list;
        }
    }
}

fn on_disk(cfg: &Path) -> Hotlist {
    places::load_favorites(Some(cfg)).0
}

#[test]
fn two_hdir_add_and_remove_and_neither_undoes_the_other() {
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path();
    places::save_favorites(
        cfg,
        &list(vec![named("/a", "A"), HotEntry::Separator, dir("/b")]),
    )
    .unwrap();
    let (mut one, mut two) = (One::start(cfg), One::start(cfg));
    one.change(cfg, |l| assert!(l.add(Path::new("/one"), None)), Vec::new());
    two.change(cfg, |l| assert!(l.add(Path::new("/two"), None)), Vec::new());
    let want = |first: HotEntry| {
        let mut v = vec![first, HotEntry::Separator, dir("/b")];
        v.extend([dir("/two"), dir("/one")]);
        v
    };
    let got = on_disk(cfg);
    assert_eq!(got.len(), 5, "{got:?}");
    for e in want(named("/a", "A")) {
        assert!(e.is_separator() || got.position_of(&e).is_some(), "{got:?}");
    }
    assert!(got.entries()[1].is_separator(), "{got:?}");
    // two removes /a; one, which still has it, saves again
    two.change(cfg, |l| assert!(l.remove(0).is_some()), Vec::new());
    one.change(
        cfg,
        |l| assert!(l.add(Path::new("/late"), None)),
        Vec::new(),
    );
    let got = on_disk(cfg);
    assert!(!got.contains(Path::new("/a")), "{got:?}");
    for p in ["/b", "/one", "/two", "/late"] {
        assert!(got.contains(Path::new(p)), "{p}: {got:?}");
    }
}

#[test]
fn a_move_follows_entries_the_other_hdir_added() {
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path();
    let (mut one, mut two) = (One::start(cfg), One::start(cfg));
    two.change(
        cfg,
        |l| assert!(l.add(Path::new("/d/x"), Some("X"))),
        Vec::new(),
    );
    one.change(cfg, |_| {}, moves(&[("/d", "/e")]));
    assert_eq!(on_disk(cfg), list(vec![named("/e/x", "X")]));
}

#[test]
fn a_move_alone_makes_no_file() {
    let t = tempfile::tempdir().unwrap();
    let mut one = One::start(t.path());
    one.change(t.path(), |_| {}, moves(&[("/d", "/e")]));
    assert!(!places::favorites_file(t.path()).exists());
}

#[test]
fn a_check_gives_a_changed_file_once() {
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path();
    let mut sync = FavSync::default();
    assert_eq!(sync.check(cfg, true), None, "no file");
    places::save_favorites(cfg, &list(vec![dir("/a")])).unwrap();
    assert_eq!(sync.check(cfg, true), Some(list(vec![dir("/a")])));
    assert_eq!(sync.check(cfg, true), None, "not changed");
    places::save_favorites(cfg, &list(vec![dir("/a"), dir("/longer")])).unwrap();
    assert_eq!(
        sync.check(cfg, true),
        Some(list(vec![dir("/a"), dir("/longer")]))
    );
    fs::write(places::favorites_file(cfg), "not toml").unwrap();
    assert_eq!(sync.check(cfg, true), None, "unreadable");
}
