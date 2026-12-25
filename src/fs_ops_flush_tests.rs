//! The order of flushes, renames and deletes (HDIR-351).

use super::*;
use crate::durable::{Disk, Unflushed, with_disk};
use crate::i18n::{Lang, with_lang};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

pub(crate) type Log = Arc<Mutex<Vec<String>>>;

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) log: Log,
    /// Files a batch of a move takes; 0: as many as the real one.
    pub(crate) batch: usize,
    pub(crate) fail: bool,
    /// Set this and wait to be told to stop: a flush that takes long.
    pub(crate) hang: Option<Arc<AtomicBool>>,
    /// What another program does while the flush runs: after the copies,
    /// before any delete.
    pub(crate) meanwhile: Option<Box<dyn Fn() + Send + Sync>>,
    /// Reported by the flush as not flushed.
    pub(crate) missed: Vec<PathBuf>,
    /// See [`Disk::within`]; 0: as many as the real one.
    pub(crate) within: usize,
}

impl Recorder {
    fn say(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }
    pub(crate) fn lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Disk for Recorder {
    fn written(&self, _: &fs::File, path: &Path) -> io::Result<()> {
        self.say(format!("written {}", name(path)));
        Ok(())
    }
    fn before_replace(&self, _: &fs::File, dest: &Path) -> io::Result<()> {
        // what is there at this moment: the file to be replaced
        let there = fs::read_to_string(dest).unwrap_or_default();
        self.say(format!("replace {} ({there})", name(dest)));
        if self.fail {
            return Err(io::Error::other("disk gone"));
        }
        Ok(())
    }
    fn settle(&self, set: &Unflushed, stop: &AtomicBool) -> io::Result<Vec<PathBuf>> {
        let folders: Vec<String> = set.dirs.iter().map(|p| name(p)).collect();
        self.say(format!("folders {}", folders.join(",")));
        let mut files: Vec<String> = set.files.iter().map(|p| name(p)).collect();
        files.sort();
        self.say(format!("settle {}", files.join(",")));
        if let Some(cancel) = &self.hang {
            cancel.store(true, Ordering::Relaxed);
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        if self.fail {
            return Err(io::Error::other("disk gone"));
        }
        if let Some(f) = &self.meanwhile {
            f();
        }
        Ok(self.missed.clone())
    }
    fn within(&self) -> usize {
        match self.within {
            0 => usize::MAX,
            n => n,
        }
    }
    fn batch(&self) -> (usize, u64) {
        match self.batch {
            0 => (usize::MAX, u64::MAX),
            n => (n, u64::MAX),
        }
    }
}

struct Ctl {
    log: Log,
    cancel: Arc<AtomicBool>,
    action: ConflictAction,
    /// Cancel once this file is done.
    cancel_after: Option<&'static str>,
}

impl Ctl {
    fn new(r: &Recorder, action: ConflictAction) -> Self {
        Ctl {
            log: Arc::clone(&r.log),
            cancel: Arc::default(),
            action,
            cancel_after: None,
        }
    }
}

impl OpControl for Ctl {
    fn on_progress(&mut self, _: u64, _: &Path) {}
    fn on_file_done(&mut self, p: &Path) {
        if self.cancel_after == Some(name(p).as_str()) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
    fn on_flushing(&mut self, on: bool) {
        self.log.lock().unwrap().push(format!("flushing {on}"));
    }
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn on_conflict(&mut self, _: &Path) -> ConflictAction {
        self.action
    }
}

/// `files` in `src/`, and an empty `dst/`.
fn setup(files: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>, PathBuf) {
    let t = tempdir().unwrap();
    let (src, dst) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    let sources = files
        .iter()
        .map(|f| {
            let p = src.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "new").unwrap();
            p
        })
        .collect();
    (t, sources, dst)
}

/// A move to "another disk" with every delete of a source logged.
fn cross_move(rec: &Arc<Recorder>, sources: &[PathBuf], dst: &Path, ctl: &mut Ctl) -> OpReport {
    let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
    let log = Arc::clone(&rec.log);
    let remove = move |p: &Path| {
        log.lock().unwrap().push(format!("remove {}", name(p)));
        remove_entry(p)
    };
    with_disk(rec.clone(), || {
        move_items_with_remove(sources, dst, ctl, &exdev, &remove)
    })
}

/// The log without the "flushing" and "written" lines.
fn order(rec: &Recorder) -> Vec<String> {
    let mut lines = rec.lines();
    let noise = ["flushing", "written", "folders"];
    lines.retain(|l| !noise.iter().any(|n| l.starts_with(n)));
    lines
}

const NAMES: [&str; 3] = ["a b", "한글", "it's 'q'"];

#[test]
fn a_move_to_another_disk_deletes_a_batch_only_after_its_flush() {
    let (_t, sources, dst) = setup(&NAMES);
    let rec = Arc::new(Recorder {
        batch: 2,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, &sources, &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Done);
    assert_eq!(
        order(&rec),
        [
            "settle a b,한글",
            "remove a b",
            "remove 한글",
            "settle it's 'q'",
            "remove it's 'q'",
        ]
    );
    assert_eq!(r.done_sources, sources);
    assert_eq!(r.copied, 3);
    assert_eq!(r.moved.len(), 3);
    assert!(sources.iter().all(|s| !s.exists()));
}

#[test]
fn a_new_copy_does_not_wait_for_a_flush_of_its_own() {
    let (_t, sources, dst) = setup(&NAMES);
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = with_disk(rec.clone(), || copy_items(&sources, &dst, &mut ctl));
    assert_eq!(r.outcome, OpOutcome::Done);
    let mut lines = rec.lines();
    lines.retain(|l| !l.starts_with("folders"));
    assert_eq!(
        lines[3..],
        [
            "flushing true",
            "settle a b,it's 'q',한글",
            "flushing false"
        ]
    );
    assert!(!rec.lines().iter().any(|l| l.starts_with("replace")));
}

// Windows flushes each file as it is written
#[cfg(unix)]
#[test]
fn a_replacement_is_flushed_before_the_rename() {
    let (_t, sources, dst) = setup(&["f"]);
    fs::write(dst.join("f"), "old").unwrap();
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Overwrite);
    with_disk(rec.clone(), || copy_items(&sources, &dst, &mut ctl));
    assert_eq!(order(&rec)[0], "replace f (old)");
    assert_eq!(fs::read_to_string(dst.join("f")).unwrap(), "new");
}

// Windows flushes each file as it is written
#[cfg(unix)]
#[test]
fn a_file_that_appeared_meanwhile_is_flushed_over_too() {
    let (_t, sources, dst) = setup(&["f"]);
    let rec = Arc::new(Recorder::default());
    struct Late(PathBuf);
    impl OpControl for Late {
        fn on_progress(&mut self, _: u64, _: &Path) {
            fs::write(&self.0, "old").unwrap();
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Overwrite
        }
    }
    let mut late = Late(dst.join("f"));
    with_disk(rec.clone(), || copy_items(&sources, &dst, &mut late));
    assert_eq!(order(&rec)[0], "replace f (old)");
}

// Windows flushes each file as it is written
#[cfg(unix)]
#[test]
fn a_failed_flush_before_a_replacement_keeps_the_old_file() {
    let (_t, sources, dst) = setup(&["f"]);
    fs::write(dst.join("f"), "old").unwrap();
    let rec = Arc::new(Recorder {
        fail: true,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Overwrite);
    let r = with_disk(rec.clone(), || copy_items(&sources, &dst, &mut ctl));
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert_eq!(fs::read_to_string(dst.join("f")).unwrap(), "old");
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 1, "no temp left");
}

#[test]
fn a_flush_that_fails_stops_the_deletes_and_says_so() {
    let (_t, sources, dst) = setup(&NAMES);
    let rec = Arc::new(Recorder {
        batch: 2,
        fail: true,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, &sources, &dst, &mut ctl);
    let OpOutcome::Failed(why) = &r.outcome else {
        panic!("{r:?}")
    };
    assert!(why.contains("disk gone"), "{why}");
    assert_eq!(order(&rec), ["settle a b,한글"]);
    assert!(sources.iter().all(|s| s.exists()));
    assert!(r.moved.is_empty() && r.done_sources.is_empty(), "{r:?}");
    assert_eq!(r.copied, 0);
    assert_eq!(r.partial, 2);
    assert!(!r.warnings.is_empty());
    assert!(!dst.join(NAMES[2]).exists(), "nothing more is copied");
}

#[test]
fn a_copy_says_when_it_could_not_be_flushed() {
    let (_t, sources, dst) = setup(&["a"]);
    let rec = Arc::new(Recorder {
        fail: true,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = with_disk(rec.clone(), || copy_items(&sources, &dst, &mut ctl));
    let OpOutcome::Failed(why) = &r.outcome else {
        panic!("{r:?}")
    };
    assert!(why.contains("disk gone"), "{why}");
}

#[test]
fn a_cancel_between_files_still_moves_what_was_copied() {
    let (_t, sources, dst) = setup(&NAMES);
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    ctl.cancel_after = Some("a b");
    let r = cross_move(&rec, &sources, &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    assert_eq!(order(&rec), ["settle a b", "remove a b"]);
    assert!(!sources[0].exists() && sources[1].exists());
    assert_eq!(r.done_sources, sources[..1]);
}

#[test]
fn a_cancel_during_the_last_flush_of_a_copy_keeps_what_was_copied() {
    let (_t, sources, dst) = setup(&["a"]);
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let rec = Arc::new(Recorder {
        hang: Some(Arc::clone(&ctl.cancel)),
        log: Arc::clone(&rec.log),
        ..Recorder::default()
    });
    let r = with_disk(rec.clone(), || copy_items(&sources, &dst, &mut ctl));
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    assert_eq!(fs::read_to_string(dst.join("a")).unwrap(), "new");
    assert_eq!(r.done_sources, sources);
}

#[test]
fn a_cancel_during_the_flush_of_a_move_keeps_the_sources() {
    let (_t, sources, dst) = setup(&["a"]);
    let first = Recorder::default();
    let mut ctl = Ctl::new(&first, ConflictAction::Cancel);
    let rec = Arc::new(Recorder {
        hang: Some(Arc::clone(&ctl.cancel)),
        log: Arc::clone(&first.log),
        ..Recorder::default()
    });
    let r = cross_move(&rec, &sources, &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    assert_eq!(order(&rec), ["settle a"]);
    assert!(sources[0].exists() && dst.join("a").exists());
    assert!(r.moved.is_empty());
}

#[test]
fn a_merged_folder_goes_after_the_flush_of_its_files() {
    let (_t, _, dst) = setup(&["d/x", "d/y"]);
    let src = dst.parent().unwrap().join("src/d");
    fs::create_dir(dst.join("d")).unwrap();
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Overwrite);
    let r = cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Done);
    let lines = order(&rec);
    assert_eq!(lines[0], "settle x,y", "{lines:?}");
    assert_eq!(lines.len(), 3);
    assert_eq!(r.removed_dirs, std::slice::from_ref(&src));
    assert!(!src.exists());
}

#[test]
fn a_folder_that_replaces_a_file_is_flushed_before_the_file_is_dropped() {
    for moving in [false, true] {
        let (_t, _, dst) = setup(&["d/x"]);
        let src = dst.parent().unwrap().join("src/d");
        fs::write(dst.join("d"), "old").unwrap();
        let rec = Arc::new(Recorder {
            fail: true,
            ..Recorder::default()
        });
        let mut ctl = Ctl::new(&rec, ConflictAction::Overwrite);
        let from = std::slice::from_ref(&src);
        let r = if moving {
            cross_move(&rec, from, &dst, &mut ctl)
        } else {
            with_disk(rec.clone(), || copy_items(from, &dst, &mut ctl))
        };
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
        assert!(src.join("x").exists(), "moving {moving}");
        assert_eq!(fs::read_to_string(dst.join("d")).unwrap(), "old");
    }
}

#[test]
fn an_undo_across_disks_flushes_before_it_deletes() {
    let (_t, sources, dst) = setup(&["a"]);
    for fail in [false, true] {
        let rec = Arc::new(Recorder {
            fail,
            ..Recorder::default()
        });
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let log = Arc::clone(&rec.log);
        let remove = move |p: &Path| {
            log.lock().unwrap().push("remove".into());
            remove_entry(p)
        };
        let to = dst.join(format!("b{fail}"));
        fs::write(&sources[0], "new").unwrap();
        let r = with_disk(rec.clone(), || {
            move_path_with(&sources[0], &to, &exdev, &rename_noreplace, &remove)
        });
        let lines = order(&rec);
        if fail {
            assert!(r.is_err());
            assert!(sources[0].exists() && !to.exists());
            assert!(!lines.contains(&"remove".to_string()), "{lines:?}");
        } else {
            r.unwrap();
            assert_eq!(lines.last().unwrap(), "remove", "{lines:?}");
            assert!(lines[0].starts_with("settle"), "{lines:?}");
            assert_eq!(lines.len(), 3, "data, then the name: {lines:?}");
        }
    }
}

#[test]
fn a_source_changed_after_its_copy_is_not_deleted() {
    let (_t, sources, dst) = setup(&["a", "b"]);
    let rec = Arc::new(Recorder::default());
    struct Writes(PathBuf);
    impl OpControl for Writes {
        fn on_progress(&mut self, _: u64, p: &Path) {
            if name(p) == "b" {
                fs::write(&self.0, "written while b was copied").unwrap();
            }
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }
    let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
    let mut w = Writes(sources[0].clone());
    let r = with_disk(rec, || move_items_with(&sources, &dst, &mut w, &exdev));
    assert!(sources[0].exists(), "{r:?}");
    assert!(!sources[1].exists());
    assert_eq!((r.copied, r.partial), (1, 1));
}

/// Every entry under `root`, links not followed.
fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries {
            let p = e.unwrap().path();
            let shown: Vec<String> = p
                .strip_prefix(root)
                .unwrap()
                .iter()
                .map(|c| c.to_string_lossy().into_owned())
                .collect();
            out.push(shown.join("/"));
            if fs::symlink_metadata(&p).unwrap().is_dir() {
                todo.push(p);
            }
        }
    }
    out.sort();
    out
}

/// A folder `src/d` moved "across disks" while `meanwhile` happens to it.
fn move_folder(
    meanwhile: impl Fn(&Path, &Path) + Send + Sync + 'static,
) -> (tempfile::TempDir, PathBuf, PathBuf, OpReport) {
    let (t, _, dst) = setup(&["d/a b", "d/sub/한글", "d/sub/it's 'q'"]);
    let src = t.path().join("src/d");
    let (from, to) = (src.clone(), dst.join("d"));
    let rec = Arc::new(Recorder {
        meanwhile: Some(Box::new(move || meanwhile(&from, &to))),
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl);
    (t, src, dst, r)
}

fn partly(r: &OpReport) {
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert_eq!((r.copied, r.partial), (0, 1), "{r:?}");
    assert!(r.moved.is_empty() && r.done_sources.is_empty(), "{r:?}");
}

#[test]
fn a_folder_moved_whole_leaves_nothing_behind() {
    let (t, _, dst) = setup(&["d/sub/deep/f", "d/g"]);
    let src = t.path().join("src/d");
    fs::create_dir(src.join("empty")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("g", src.join("link")).unwrap();
    // a read-only file is deleted all the same (git's objects are such)
    let mut p = fs::metadata(src.join("g")).unwrap().permissions();
    p.set_readonly(true);
    fs::set_permissions(src.join("g"), p).unwrap();
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(!src.exists(), "{:?}", tree(&src));
    assert_eq!((r.copied, r.partial), (1, 0));
}

#[test]
fn what_came_into_the_folder_during_the_move_stays() {
    let (_t, src, dst, r) = move_folder(|src, _| {
        fs::write(src.join("new"), "1").unwrap();
        fs::write(src.join("sub/newer"), "2").unwrap();
    });
    assert_eq!(tree(&src), ["new", "sub", "sub/newer"]);
    assert!(dst.join("d/sub/한글").exists());
    partly(&r);
    let said = r.warnings.join("\n");
    assert!(said.contains('2') && said.contains("new"), "{said}");
}

#[test]
fn a_file_changed_after_its_copy_stays() {
    let (_t, src, dst, r) = move_folder(|src, _| {
        fs::write(src.join("sub/한글"), "rewritten, longer").unwrap();
    });
    assert_eq!(tree(&src), ["sub", "sub/한글"]);
    assert_eq!(fs::read_to_string(dst.join("d/sub/한글")).unwrap(), "new");
    partly(&r);
    assert!(r.warnings.join("").contains("한글"), "{:?}", r.warnings);
}

#[cfg(unix)]
#[test]
fn a_folder_replaced_by_a_link_is_not_deleted_through() {
    let (t, src, _, r) = move_folder(|src, _| {
        let away = src.parent().unwrap().parent().unwrap().join("away");
        fs::rename(src.join("sub"), &away).unwrap();
        std::os::unix::fs::symlink(&away, src.join("sub")).unwrap();
    });
    assert_eq!(tree(&t.path().join("away")), ["it's 'q'", "한글"]);
    assert_eq!(tree(&src), ["sub"]);
    partly(&r);
}

#[cfg(unix)]
#[test]
fn a_source_stays_unless_its_copy_is_what_was_written() {
    let changes: [fn(&Path); 4] = [
        |copy| fs::write(copy, "shorter?no, longer").unwrap(),
        |copy| fs::remove_file(copy).unwrap(),
        |copy| {
            fs::remove_file(copy).unwrap();
            std::os::unix::fs::symlink("elsewhere", copy).unwrap();
        },
        |copy| {
            fs::remove_file(copy).unwrap();
            fs::create_dir(copy).unwrap();
        },
    ];
    for change in changes {
        let (_t, src, _, r) = move_folder(move |_, to| change(&to.join("a b")));
        assert_eq!(tree(&src), ["a b"], "{r:?}");
        partly(&r);
    }
}

#[test]
fn a_file_the_flush_could_not_reach_keeps_its_source() {
    let (_t, sources, dst) = setup(&["a", "b"]);
    let rec = Arc::new(Recorder {
        missed: vec![dst.join("a")],
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, &sources, &dst, &mut ctl);
    assert!(sources[0].exists() && !sources[1].exists(), "{r:?}");
    assert_eq!((r.copied, r.partial), (1, 1));
    assert!(r.not_on_disk, "{r:?}");
}

#[test]
fn an_undo_across_disks_leaves_what_it_did_not_copy() {
    let (t, _, dst) = setup(&["d/a", "d/sub/b"]);
    let src = t.path().join("src/d");
    let from = src.clone();
    let rec = Arc::new(Recorder {
        meanwhile: Some(Box::new(move || {
            fs::write(from.join("sub/new"), "1").unwrap();
        })),
        ..Recorder::default()
    });
    let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
    let r = with_disk(rec, || {
        move_path_with(
            &src,
            &dst.join("d"),
            &exdev,
            &rename_noreplace,
            &remove_entry,
        )
    });
    assert_eq!(tree(&src), ["sub", "sub/new"]);
    assert_eq!(fs::read_to_string(dst.join("d/sub/b")).unwrap(), "new");
    let e = r.unwrap_err();
    let left = e.get_ref().and_then(|x| x.downcast_ref::<CleanupFailed>());
    assert!(left.is_some_and(|c| c.to_string().contains("new")), "{e}");
}

#[test]
fn a_file_that_appears_under_an_approved_overwrite_is_flushed_over() {
    let taken = || Err(io::Error::from(io::ErrorKind::AlreadyExists));
    let mut over = 0;
    let (replaced, done) = replace_approved(false, taken, || {
        over += 1;
        Ok(())
    });
    assert_eq!((replaced, done.is_ok(), over), (true, true, 1));
    let (replaced, done) = replace_approved(false, || Ok(()), || panic!("nothing there"));
    assert_eq!((replaced, done.is_ok()), (false, true));
    let (replaced, done) = replace_approved(true, || panic!("something there"), || Ok(()));
    assert_eq!((replaced, done.is_ok()), (true, true));
}

#[test]
fn a_move_cut_short_inside_a_folder_still_flushes_what_it_wrote() {
    let (t, _, dst) = setup(&["d/a", "d/b"]);
    let src = t.path().join("src/d");
    let rec = Arc::new(Recorder::default());
    struct First(AtomicBool);
    impl OpControl for First {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn on_file_done(&mut self, _: &Path) {
            self.0.store(true, Ordering::Relaxed);
        }
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }
    let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
    let mut ctl = First(AtomicBool::new(false));
    let r = with_disk(rec.clone(), || {
        move_items_with(std::slice::from_ref(&src), &dst, &mut ctl, &exdev)
    });
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    assert_eq!(order(&rec).len(), 1, "{:?}", rec.lines());
    assert!(src.join("a").exists() && src.join("b").exists());
}

#[test]
fn a_huge_folder_is_flushed_on_the_way_and_deleted_at_its_end() {
    let (t, _, dst) = setup(&["d/1", "d/2", "d/3", "d/4", "d/5"]);
    let src = t.path().join("src/d");
    let rec = Arc::new(Recorder {
        within: 4, // files and folders
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    let lines = order(&rec);
    let settles = lines.iter().filter(|l| l.starts_with("settle")).count();
    assert_eq!(settles, 3, "{lines:?}");
    let first_delete = lines.iter().position(|l| l.starts_with("remove")).unwrap();
    assert!(
        lines[first_delete..]
            .iter()
            .all(|l| l.starts_with("remove")),
        "{lines:?}"
    );
    assert!(!src.exists());
}

#[test]
fn the_folder_entries_are_flushed_before_the_delete() {
    let (t, _, dst) = setup(&["d/sub/f"]);
    let src = t.path().join("src/d");
    let rec = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl);
    let lines = rec.lines();
    let at = |start: &str| lines.iter().position(|l| l.starts_with(start)).unwrap();
    let folders = &lines[at("folders")];
    for folder in ["dst", "d", "sub"] {
        assert!(
            folders["folders ".len()..].split(',').any(|f| f == folder),
            "{folder}: {folders}"
        );
    }
    assert!(at("folders") < at("remove"), "{lines:?}");
}

#[test]
fn a_flush_that_fails_is_said_in_the_report_and_the_job_window() {
    let (_t, sources, dst) = setup(&["a"]);
    let rec = Arc::new(Recorder {
        fail: true,
        ..Recorder::default()
    });
    #[derive(Default)]
    struct Marks(Vec<(Mark, PathBuf)>);
    impl OpControl for Marks {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn on_line(&mut self, mark: Mark, path: &Path) {
            self.0.push((mark, path.to_path_buf()));
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }
    let mut ctl = Marks::default();
    let r = with_disk(rec, || copy_items(&sources, &dst, &mut ctl));
    assert!(r.not_on_disk, "{r:?}");
    assert_eq!(ctl.0, [(Mark::Unsure, dst.clone())]);
}

#[test]
fn a_tree_of_empty_folders_is_flushed_on_the_way() {
    let (t, _, dst) = setup(&[]);
    let src = t.path().join("src/d");
    for n in 0..9 {
        fs::create_dir_all(src.join(n.to_string())).unwrap();
    }
    let rec = Arc::new(Recorder {
        within: 4,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    let lines = order(&rec);
    let settles = lines.iter().filter(|l| l.starts_with("settle")).count();
    // each folder is held with the one it is in, so of d and d/0..d/8 the cap
    // of 4 is reached at d/1, d/4 and d/7; the end flushes what is left
    assert_eq!(settles, 4, "{lines:?}");
}

/// The warnings of [`move_folder`] in `lang`, and the source left.
fn said_after(
    lang: Lang,
    meanwhile: impl Fn(&Path, &Path) + Send + Sync + 'static,
) -> (tempfile::TempDir, Vec<String>, String) {
    let (t, src, _, r) = with_lang(lang, || move_folder(meanwhile));
    partly(&r);
    (t, tree(&src), r.warnings.join("\n"))
}

#[test]
fn only_system_files_left_are_said_to_be_that_and_stay() {
    let litter = |src: &Path, _: &Path| {
        fs::write(src.join(".DS_Store"), "1").unwrap();
        fs::write(src.join("sub/THUMBS.db"), "2").unwrap();
        fs::write(src.join("sub/Desktop.INI"), "3").unwrap();
    };
    for (lang, only) in [
        (Lang::Ko, "시스템이 만든 파일만 원본에 남김 (나머지는 옮김)"),
        (
            Lang::En,
            "only system files are left in the source (the rest has been moved)",
        ),
    ] {
        let (_t, left, said) = said_after(lang, litter);
        assert_eq!(
            left,
            [".DS_Store", "sub", "sub/Desktop.INI", "sub/THUMBS.db"]
        );
        assert!(said.contains(only), "{said}");
        for name in [".DS_Store", "THUMBS.db", "Desktop.INI"] {
            assert!(said.contains(name), "{name}: {said}");
        }
    }
}

#[test]
fn a_system_file_changed_after_its_copy_is_said_to_be_one() {
    let (t, _, dst) = setup(&["d/.DS_Store", "d/._.DS_Store", "d/f"]);
    let src = t.path().join("src/d");
    let from = src.clone();
    let rec = Arc::new(Recorder {
        meanwhile: Some(Box::new(move || {
            for f in [".DS_Store", "._.DS_Store"] {
                fs::write(from.join(f), "rewritten, longer").unwrap();
            }
        })),
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = with_lang(Lang::En, || {
        cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl)
    });
    partly(&r);
    assert_eq!(tree(&src), [".DS_Store", "._.DS_Store"], "{r:?}");
    let said = r.warnings.join("\n");
    assert!(said.contains("only system files are left"), "{said}");
}

#[test]
fn system_files_and_anything_else_left_get_the_normal_text() {
    let others: [fn(&Path); 3] = [
        |src| fs::write(src.join("mine"), "1").unwrap(),
        |src| fs::create_dir(src.join("empty")).unwrap(),
        // a folder that only has the name
        |src| fs::create_dir(src.join("desktop.ini")).unwrap(),
    ];
    for other in others {
        let (_t, _, said) = said_after(Lang::En, move |src, _| {
            fs::write(src.join(".DS_Store"), "1").unwrap();
            other(src);
        });
        assert!(!said.contains("system files"), "{said}");
        assert!(said.contains("new since the copy"), "{said}");
    }
}

#[test]
fn a_system_file_with_an_unconfirmed_copy_gets_the_normal_text() {
    let (t, _, dst) = setup(&["d/.DS_Store", "d/f"]);
    let src = t.path().join("src/d");
    let rec = Arc::new(Recorder {
        missed: vec![dst.join("d/.DS_Store")],
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = with_lang(Lang::En, || {
        cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl)
    });
    let said = r.warnings.join("\n");
    assert!(!said.contains("system files"), "{said}");
    let named = Path::new("d").join(".DS_Store");
    let want = format!("1 with an unconfirmed copy: {}", named.display());
    assert!(
        said.contains(&want) && !said.contains("since the copy"),
        "{said}"
    );
}

#[test]
fn a_source_that_went_away_meanwhile_is_not_said_to_be_left() {
    let t = tempdir().unwrap();
    let src = t.path().join("d");
    for failed in [false, true] {
        let left = Stayed {
            failed,
            ..Stayed::default()
        };
        let ko = with_lang(Lang::Ko, || left.warning(&src));
        assert!(ko.ends_with("d: 원본이 그사이 사라짐"), "{ko}");
        let en = with_lang(Lang::En, || left.warning(&src));
        assert!(en.ends_with("d: the source went away meanwhile"), "{en}");
    }
}

#[test]
fn each_reason_a_source_stayed_is_counted_and_named_the_worst_first() {
    for (lang, head, parts) in [
        (
            Lang::Ko,
            "원본 일부 정리 실패",
            [
                "삭제 실패 1개: ",
                "복사본 확인 못함 1개: ",
                "복사 뒤 바뀜 1개: ",
                "복사 뒤 새로 생김 2개: ",
            ],
        ),
        (
            Lang::En,
            "Could not clean up all of",
            [
                "1 could not be deleted: ",
                "1 with an unconfirmed copy: ",
                "1 changed since the copy: ",
                "2 new since the copy: ",
            ],
        ),
    ] {
        let (t, _, dst) = setup(&["d/changed", "d/stuck", "d/unsure 한"]);
        let src = t.path().join("src/d");
        let from = src.clone();
        let rec = Arc::new(Recorder {
            missed: vec![dst.join("d/unsure 한")],
            meanwhile: Some(Box::new(move || {
                fs::write(from.join("changed"), "rewritten, longer").unwrap();
                fs::write(from.join("x new"), "1").unwrap();
                fs::write(from.join("y new"), "2").unwrap();
            })),
            ..Recorder::default()
        });
        let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let remove = |p: &Path| {
            if name(p) == "stuck" {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                remove_entry(p)
            }
        };
        let r = with_lang(lang, || {
            with_disk(rec.clone(), || {
                move_items_with_remove(std::slice::from_ref(&src), &dst, &mut ctl, &exdev, &remove)
            })
        });
        partly(&r);
        assert_eq!(
            tree(&src),
            ["changed", "stuck", "unsure 한", "x new", "y new"]
        );
        let said = r.warnings.last().unwrap();
        assert!(said.contains(head), "{said}");
        let at: Vec<usize> = parts
            .iter()
            .map(|p| said.find(p).unwrap_or_else(|| panic!("{p}: {said}")))
            .collect();
        assert!(at.is_sorted(), "{said}");
        // one name each, so the line stays short
        assert!(said.contains("x new") && !said.contains("y new"), "{said}");
    }
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_looked_into_is_not_called_new() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, src, _, r) = with_lang(Lang::En, || {
        move_folder(|src, _| {
            fs::set_permissions(src.join("sub"), fs::Permissions::from_mode(0o000)).unwrap();
        })
    });
    if !src.join("sub").exists() {
        eprintln!("SKIPPED: root looks into any folder");
        return;
    }
    fs::set_permissions(src.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    let said = r.warnings.join("\n");
    assert!(said.contains("could not be deleted"), "{said}");
    assert!(!said.contains("new since"), "{said}");
}

#[test]
fn a_copy_the_flush_could_not_reach_is_named() {
    let (_t, sources, _) = setup(&["it's 한", "b", "c"]);
    let ko = with_lang(Lang::Ko, || missed_warning(&sources[..1])).unwrap();
    assert!(ko.ends_with("it's 한") && !ko.contains('외'), "{ko}");
    let ko = with_lang(Lang::Ko, || missed_warning(&sources)).unwrap();
    assert!(ko.contains("3개") && ko.ends_with("it's 한 외 2개"), "{ko}");
    let en = with_lang(Lang::En, || missed_warning(&sources)).unwrap();
    assert!(
        en.starts_with("3 copies") && en.ends_with("it's 한 and 2 more"),
        "{en}"
    );
}

// macOS's rmdir takes `._` files along when nothing else is in the folder
#[test]
fn a_dot_underscore_file_that_arrives_during_a_move_stays() {
    let (_t, src, _, r) = with_lang(Lang::En, || {
        move_folder(|src, _| {
            fs::write(src.join("sub/._it's 한"), "theirs").unwrap();
        })
    });
    partly(&r);
    assert_eq!(tree(&src), ["sub", "sub/._it's 한"], "{r:?}");
    assert_eq!(
        fs::read_to_string(src.join("sub/._it's 한")).unwrap(),
        "theirs"
    );
    let said = r.warnings.join("\n");
    assert!(
        said.contains("1 new since the copy: ") && said.contains("._it's 한"),
        "{said}"
    );
}

#[test]
fn a_dot_underscore_file_changed_since_its_copy_stays() {
    let (t, _, dst) = setup(&["d/._x", "d/f"]);
    let src = t.path().join("src/d");
    let from = src.clone();
    let rec = Arc::new(Recorder {
        meanwhile: Some(Box::new(move || {
            fs::write(from.join("._x"), "rewritten, longer").unwrap();
        })),
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&rec, ConflictAction::Cancel);
    let r = with_lang(Lang::En, || {
        cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl)
    });
    partly(&r);
    assert_eq!(tree(&src), ["._x"], "{r:?}");
    assert_eq!(
        fs::read_to_string(src.join("._x")).unwrap(),
        "rewritten, longer"
    );
    let said = r.warnings.join("\n");
    assert!(said.contains("1 changed since the copy: d"), "{said}");
}

#[test]
fn a_merged_source_folder_with_a_dot_underscore_file_stays() {
    for (lang, kept) in [
        (Lang::Ko, "비어 있지 않아 원본 폴더를 남김: ._x"),
        (Lang::En, "source folder kept, it is not empty: ._x"),
    ] {
        let (t, _, dst) = setup(&["d/f"]);
        let src = t.path().join("src/d");
        fs::create_dir(dst.join("d")).unwrap();
        let from = src.clone();
        let rec = Arc::new(Recorder {
            meanwhile: Some(Box::new(move || {
                fs::write(from.join("._x"), "theirs").unwrap();
            })),
            ..Recorder::default()
        });
        let mut ctl = Ctl::new(&rec, ConflictAction::Overwrite);
        let r = with_lang(lang, || {
            cross_move(&rec, std::slice::from_ref(&src), &dst, &mut ctl)
        });
        assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
        assert_eq!((r.copied, r.partial), (0, 1), "{r:?}");
        assert!(r.removed_dirs.is_empty(), "{r:?}");
        assert_eq!(tree(&src), ["._x"], "{r:?}");
        assert_eq!(fs::read_to_string(src.join("._x")).unwrap(), "theirs");
        let said = r.warnings.join("\n");
        assert!(said.contains(kept), "{said}");
    }
}
