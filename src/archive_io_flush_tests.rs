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

#[cfg(unix)]
const NAME: &str = "한글 it's \"q\".txt";
// (no `"`, `?` or line end in a name there)
#[cfg(windows)]
const NAME: &str = "한글 it's -a.txt";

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
        extract(arc, Kind::Zip, &plan, dest, false, ctl, &Limits::default())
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
    // each folder is held with the one it is in, so of d and d/0..d/8 the cap
    // of 4 is reached at d/1, d/4 and d/7; the end flushes what is left
    assert_eq!(settles, 4, "{lines:?}");
}

// ---- packing (HDIR-373) ----

/// A source file and `out/` with an old archive in it.
fn packing(kind: Kind) -> (TempDir, PathBuf, PathBuf) {
    let t = tempdir().unwrap();
    let src = t.path().join(NAME);
    fs::write(&src, "NEW").unwrap();
    let out = t.path().join("out");
    fs::create_dir(&out).unwrap();
    let dest = out.join(if kind == Kind::Zip {
        "a.zip"
    } else {
        "a.tar.gz"
    });
    fs::write(&dest, "OLD").unwrap();
    (t, src, dest)
}

fn pack(
    src: &Path,
    dest: &Path,
    kind: Kind,
    overwrite: bool,
    r: &Arc<Recorder>,
) -> Result<Option<PackReport>, String> {
    let cancel = AtomicBool::new(false);
    with_disk(r.clone(), || {
        let sources = [src.to_path_buf()];
        create_archive(dest, &sources, kind, overwrite, &cancel, |_, _| {})
    })
}

#[test]
fn an_archive_is_on_the_disk_before_it_takes_the_old_ones_place() {
    for kind in [Kind::Zip, Kind::TarGz] {
        let (_t, src, dest) = packing(kind);
        let r = Arc::new(Recorder::default());
        pack(&src, &dest, kind, true, &r).unwrap().unwrap();
        let name = dest.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            r.lines(),
            [
                format!("written {name}"),
                format!("replace {name} (OLD)"),
                "folders out".to_string(),
                format!("settle {name}"),
            ]
        );
        assert_ne!(fs::read(&dest).unwrap(), b"OLD");
    }
}

#[test]
fn a_failing_flush_keeps_the_old_archive_and_no_temporary_file() {
    let (_t, src, dest) = packing(Kind::Zip);
    let r = Arc::new(Recorder {
        fail: true,
        ..Default::default()
    });
    let e = pack(&src, &dest, Kind::Zip, true, &r).err().unwrap();
    assert!(e.contains("disk gone"), "{e}");
    assert_eq!(fs::read(&dest).unwrap(), b"OLD");
    assert_eq!(names(dest.parent().unwrap()), ["a.zip"]);
}

/// Nothing to replace: it is in place, and the folder could not be flushed,
/// or Esc cut the flush off. Neither is a failure or a cancel.
#[test]
fn a_new_archive_that_could_not_be_flushed_is_there_and_told_so() {
    for esc in [false, true] {
        let (_t, src, dest) = packing(Kind::Zip);
        fs::remove_file(&dest).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let r = Arc::new(Recorder {
            fail: !esc,
            hang: esc.then(|| Arc::clone(&cancel)),
            ..Default::default()
        });
        let report = with_disk(r.clone(), || {
            let sources = [src.to_path_buf()];
            create_archive(&dest, &sources, Kind::Zip, false, &cancel, |_, _| {})
        });
        let why = report.unwrap().unwrap().unsure.unwrap();
        assert_eq!(why.contains("disk gone"), !esc, "{why}");
        // its own words, not those of a copy
        assert!(!why.contains("복사") && !why.contains("copied"), "{why}");
        assert!(dest.exists());
    }
}

/// On a drive where `._sub` goes with `sub` ([`crate::apple_double`]): neither
/// a folder nor a file is made beside the user's own `._` file.
#[cfg(unix)]
#[test]
fn unpacking_spares_the_users_file_beside_a_new_name() {
    use crate::apple_double::{Look, with_look};
    let text_beside = |p: &Path| {
        let dot = p.file_name().unwrap().to_string_lossy().starts_with("._");
        (dot && p.exists()).then_some(Look {
            regular: true,
            refused: true,
            magic: false,
        })
    };
    for (entry, top) in [("sub/f", "sub"), ("f", "f")] {
        let (_t, arc, dest) = setup(entry);
        let own = dest.join(format!("._{top}"));
        fs::write(&own, "MINE").unwrap();
        let r = Arc::new(Recorder::default());
        let report = with_look(text_beside, || {
            unpack(&arc, top, &dest, &r, &mut Ctl::new(&r))
        });
        assert_eq!(names(&dest), [format!("._{top}")], "{report:?}");
        assert_eq!(read(&own), "MINE");
        let said = format!("{report:?}");
        assert!(said.contains(&format!("._{top} ")), "{said}");
    }
}
