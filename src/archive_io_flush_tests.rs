//! Replacing a file while unpacking (HDIR-353): the old one stays until the
//! new one is complete and on the disk.

use super::tests::{Item, make};
use super::*;
use crate::archive::plan_extract;
use crate::durable::with_disk;
use crate::fs_ops::flush_tests::Recorder;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tempfile::{TempDir, tempdir};

/// What another program, or the disk, does while an entry is being written.
type Hook = Box<dyn FnMut(&Path)>;

struct Ctl {
    log: crate::fs_ops::flush_tests::Log,
    cancel: Arc<AtomicBool>,
    action: ConflictAction,
    asked: usize,
    on_data: Option<Hook>,
}

impl Ctl {
    fn new(r: &Recorder) -> Self {
        Ctl {
            log: Arc::clone(&r.log),
            cancel: Arc::default(),
            action: ConflictAction::Overwrite,
            asked: 0,
            on_data: None,
        }
    }
}

impl OpControl for Ctl {
    fn on_progress(&mut self, _: u64, target: &Path) {
        if let Some(f) = &mut self.on_data {
            f(target);
        }
    }
    fn on_flushing(&mut self, on: bool) {
        self.log.lock().unwrap().push(format!("flushing {on}"));
    }
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn on_conflict(&mut self, _: &Path) -> ConflictAction {
        self.asked += 1;
        self.action
    }
}

const NAME: &str = "한글 it's \"q\".txt";

/// An archive holding `entry` with "NEW", and an empty `out/`.
fn setup(entry: &str) -> (TempDir, PathBuf, PathBuf) {
    let t = tempdir().unwrap();
    let arc = t.path().join("a.zip");
    make(Kind::Zip, &arc, &[Item::File(entry, b"NEW")]);
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    (t, arc, dest)
}

fn unpack(arc: &Path, entry: &str, dest: &Path, r: &Arc<Recorder>, ctl: &mut Ctl) -> OpReport {
    let idx = read_index(arc, Kind::Zip, false, 100).unwrap();
    let plan = plan_extract(&idx, &[], &[entry.to_string()], false);
    with_disk(r.clone(), || {
        extract(arc, Kind::Zip, &plan, dest, ctl, &Limits::default())
    })
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| format!("<{e}>"))
}

/// The part file of `dir` goes, so the rename into place fails.
#[cfg(unix)]
fn lose_the_part(dir: PathBuf) -> Hook {
    Box::new(move |_| {
        for n in names(&dir) {
            if n.starts_with(".hdir-part-") {
                fs::remove_file(dir.join(n)).unwrap();
            }
        }
    })
}

#[cfg(unix)]
#[test]
fn a_rename_that_fails_leaves_the_old_file() {
    let (_t, arc, dest) = setup(NAME);
    fs::write(dest.join(NAME), "OLD").unwrap();
    let r = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&r);
    ctl.on_data = Some(lose_the_part(dest.clone()));
    let report = unpack(&arc, NAME, &dest, &r, &mut ctl);
    assert_eq!(read(&dest.join(NAME)), "OLD");
    assert_eq!((report.overwritten, report.skipped), (0, 1), "{report:?}");
    assert_eq!(names(&dest), [NAME]);
}

#[test]
fn the_new_data_is_flushed_before_it_replaces_the_old_file() {
    let (_t, arc, dest) = setup(NAME);
    fs::write(dest.join(NAME), "OLD").unwrap();
    let r = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&r);
    let report = unpack(&arc, NAME, &dest, &r, &mut ctl);
    assert_eq!(report.outcome, OpOutcome::Done, "{report:?}");
    assert_eq!(report.overwritten, 1);
    let lines = r.lines();
    let mut want = vec![format!("written {NAME}")];
    // Windows flushes a file as it is written and renames it closed
    if cfg!(unix) {
        want.push(format!("replace {NAME} (OLD)"));
    }
    want.extend([
        "flushing true".into(),
        "folders out".into(),
        format!("settle {NAME}"),
        "flushing false".into(),
    ]);
    assert_eq!(lines, want);
    assert_eq!(read(&dest.join(NAME)), "NEW");
}

#[cfg(unix)]
#[test]
fn a_flush_that_fails_keeps_the_old_file_and_no_part() {
    let (_t, arc, dest) = setup(NAME);
    fs::write(dest.join(NAME), "OLD").unwrap();
    let r = Arc::new(Recorder {
        fail: true,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&r);
    let report = unpack(&arc, NAME, &dest, &r, &mut ctl);
    assert_eq!(read(&dest.join(NAME)), "OLD");
    assert_eq!((report.overwritten, report.skipped), (0, 1), "{report:?}");
    assert_eq!(names(&dest), [NAME]);
}

#[test]
fn a_cancel_in_the_middle_keeps_the_old_file_and_no_part() {
    let (_t, arc, dest) = setup(NAME);
    fs::write(dest.join(NAME), "OLD").unwrap();
    let r = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&r);
    let cancel = Arc::clone(&ctl.cancel);
    ctl.on_data = Some(Box::new(move |_| cancel.store(true, Ordering::Relaxed)));
    let report = unpack(&arc, NAME, &dest, &r, &mut ctl);
    assert_eq!(report.outcome, OpOutcome::Cancelled);
    assert_eq!(read(&dest.join(NAME)), "OLD");
    assert_eq!(names(&dest), [NAME]);
}

#[test]
fn what_was_unpacked_before_a_cancel_is_still_flushed() {
    let t = tempdir().unwrap();
    let arc = t.path().join("a.zip");
    make(
        Kind::Zip,
        &arc,
        &[Item::File("d/a", b"1"), Item::File("d/b", b"2")],
    );
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let r = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&r);
    let cancel = Arc::clone(&ctl.cancel);
    ctl.on_data = Some(Box::new(move |target| {
        if target.ends_with("b") {
            cancel.store(true, Ordering::Relaxed);
        }
    }));
    let report = unpack(&arc, "d", &dest, &r, &mut ctl);
    assert_eq!(report.outcome, OpOutcome::Cancelled);
    let lines = r.lines();
    assert!(lines.contains(&"folders out,d".to_string()), "{lines:?}");
    assert!(lines.contains(&"settle a".to_string()), "{lines:?}");
    assert_eq!(lines.iter().filter(|l| l.starts_with("settle")).count(), 1);
    assert!(!report.not_on_disk);
}

#[test]
fn esc_during_the_last_flush_says_it_may_not_be_on_the_disk() {
    let (_t, arc, dest) = setup("a");
    let mut ctl = Ctl::new(&Recorder::default());
    let r = Arc::new(Recorder {
        hang: Some(Arc::clone(&ctl.cancel)),
        ..Recorder::default()
    });
    let report = unpack(&arc, "a", &dest, &r, &mut ctl);
    assert_eq!(report.outcome, OpOutcome::Cancelled, "{report:?}");
    assert!(report.not_on_disk);
}

#[test]
fn a_flush_that_fails_at_the_end_fails_the_unpacking() {
    let (_t, arc, dest) = setup("a");
    let r = Arc::new(Recorder {
        fail: true,
        ..Recorder::default()
    });
    let mut ctl = Ctl::new(&r);
    let report = unpack(&arc, "a", &dest, &r, &mut ctl);
    assert!(matches!(report.outcome, OpOutcome::Failed(_)), "{report:?}");
    assert!(report.not_on_disk);
}

/// Not asked about, so not replaced.
#[test]
fn a_file_that_appears_while_unpacking_is_asked_about() {
    let (_t, arc, dest) = setup(NAME);
    let r = Arc::new(Recorder::default());
    let mut ctl = Ctl::new(&r);
    ctl.action = ConflictAction::Skip;
    let there = dest.join(NAME);
    ctl.on_data = Some(Box::new(move |_| fs::write(&there, "THEIRS").unwrap()));
    let report = unpack(&arc, NAME, &dest, &r, &mut ctl);
    assert_eq!(ctl.asked, 1);
    assert_eq!(read(&dest.join(NAME)), "THEIRS");
    assert_eq!(report.skipped, 1, "{report:?}");
    assert_eq!(names(&dest), [NAME]);
}

#[cfg(unix)]
#[test]
fn a_link_is_replaced_and_never_written_through() {
    let (t, arc, dest) = setup(NAME);
    let outside = t.path().join("outside");
    fs::write(&outside, "OLD").unwrap();
    std::os::unix::fs::symlink(&outside, dest.join(NAME)).unwrap();
    let r = Arc::new(Recorder::default());
    let report = unpack(&arc, NAME, &dest, &r, &mut Ctl::new(&r));
    assert_eq!(report.overwritten, 1, "{report:?}");
    assert!(fs::symlink_metadata(dest.join(NAME)).unwrap().is_file());
    assert_eq!(read(&dest.join(NAME)), "NEW");
    assert_eq!(read(&outside), "OLD");
}

#[test]
fn a_read_only_file_is_replaced_once_approved() {
    let (_t, arc, dest) = setup(NAME);
    let old = dest.join(NAME);
    fs::write(&old, "OLD").unwrap();
    let mut ro = fs::metadata(&old).unwrap().permissions();
    ro.set_readonly(true);
    fs::set_permissions(&old, ro).unwrap();
    let r = Arc::new(Recorder::default());
    let report = unpack(&arc, NAME, &dest, &r, &mut Ctl::new(&r));
    assert_eq!(report.overwritten, 1, "{report:?}");
    assert_eq!(read(&old), "NEW");
}

#[test]
fn another_name_of_a_hard_linked_file_keeps_the_old_data() {
    let (t, arc, dest) = setup(NAME);
    let other = t.path().join("other");
    fs::write(&other, "OLD").unwrap();
    fs::hard_link(&other, dest.join(NAME)).unwrap();
    let r = Arc::new(Recorder::default());
    let report = unpack(&arc, NAME, &dest, &r, &mut Ctl::new(&r));
    assert_eq!(report.overwritten, 1, "{report:?}");
    assert_eq!(read(&dest.join(NAME)), "NEW");
    assert_eq!(read(&other), "OLD");
}

/// Where names ignore case, the replaced file takes the entry's spelling.
#[test]
fn a_replaced_file_takes_the_name_in_the_archive() {
    let (_t, arc, dest) = setup("Read Me");
    fs::write(dest.join("read me"), "OLD").unwrap();
    let blind = dest.join("Read Me").exists();
    let r = Arc::new(Recorder::default());
    let report = unpack(&arc, "Read Me", &dest, &r, &mut Ctl::new(&r));
    assert_eq!(report.outcome, OpOutcome::Done);
    let want: &[&str] = if blind {
        &["Read Me"]
    } else {
        &["Read Me", "read me"]
    };
    assert_eq!(names(&dest), want);
    assert_eq!(read(&dest.join("Read Me")), "NEW");
}

/// Folders count like files: the list does not grow without end.
#[test]
fn many_empty_folders_are_flushed_on_the_way() {
    let t = tempdir().unwrap();
    let arc = t.path().join("a.zip");
    let names: Vec<String> = (0..9).map(|n| format!("d/{n}/")).collect();
    let items: Vec<Item> = names.iter().map(|n| Item::Dir(n)).collect();
    make(Kind::Zip, &arc, &items);
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let r = Arc::new(Recorder {
        within: 4,
        ..Recorder::default()
    });
    let report = unpack(&arc, "d", &dest, &r, &mut Ctl::new(&r));
    assert_eq!(report.outcome, OpOutcome::Done, "{report:?}");
    let lines = r.lines();
    let settles = lines.iter().filter(|l| l.starts_with("settle")).count();
    let top = dest.join("d");
    let mut made = vec![top.clone()];
    made.extend((0..9).map(|n| top.join(n.to_string())));
    assert_eq!(settles, flushes_for(&made, 4), "{lines:?}");
}

/// Flushes a cap of `within` asks for, from the folders made: each is held
/// with the one it is in.
fn flushes_for(folders: &[PathBuf], within: usize) -> usize {
    let mut held = std::collections::BTreeSet::new();
    let mut flushes = 0;
    for f in folders {
        held.extend([f.parent().unwrap().to_path_buf(), f.clone()]);
        if held.len() >= within {
            flushes += 1;
            held.clear();
        }
    }
    // and the last one at the end
    flushes + 1
}
