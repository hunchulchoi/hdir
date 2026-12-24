//! The order of flushes, renames and deletes (HDIR-351).

use super::*;
use crate::durable::{Disk, Unflushed, with_disk};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

type Log = Arc<Mutex<Vec<String>>>;

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

#[derive(Default)]
struct Recorder {
    log: Log,
    /// Files a batch of a move takes; 0: as many as the real one.
    batch: usize,
    fail: bool,
    /// Set this and wait to be told to stop: a flush that takes long.
    hang: Option<Arc<AtomicBool>>,
}

impl Recorder {
    fn say(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }
    fn lines(&self) -> Vec<String> {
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
    fn settle(&self, set: &Unflushed, stop: &AtomicBool) -> io::Result<()> {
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
        Ok(())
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
        remove_source(p)
    };
    with_disk(rec.clone(), || {
        move_items_with_remove(sources, dst, ctl, &exdev, &remove)
    })
}

/// The log without the "flushing" and "written" lines.
fn order(rec: &Recorder) -> Vec<String> {
    let mut lines = rec.lines();
    lines.retain(|l| !l.starts_with("flushing") && !l.starts_with("written"));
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
    assert_eq!(
        rec.lines()[3..],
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
            remove_source(p)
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
