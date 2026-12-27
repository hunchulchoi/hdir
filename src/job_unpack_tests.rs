//! HDIR-435: a whole archive unpacked into a folder of its own.

use super::*;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

/// A zip of `entries`: a name ending in `/` is a folder.
fn zip_at(path: &Path, entries: &[&str]) {
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    for name in entries {
        match name.strip_suffix('/') {
            Some(dir) => w.add_directory(dir, o).unwrap(),
            None => {
                w.start_file(*name, o).unwrap();
                w.write_all(b"12345").unwrap();
            }
        }
    }
    w.finish().unwrap();
}

fn tar_gz_at(path: &Path, names: &[&str]) {
    let gz =
        flate2::write::GzEncoder::new(fs::File::create(path).unwrap(), flate2::Compression::fast());
    let mut w = tar::Builder::new(gz);
    for name in names {
        let mut h = tar::Header::new_gnu();
        h.set_size(5);
        h.set_mode(0o644);
        h.set_cksum();
        w.append_data(&mut h, name, &b"12345"[..]).unwrap();
    }
    w.into_inner().unwrap().finish().unwrap();
}

fn spec(archive: &Path, dest: &Path) -> ExtractSpec {
    let name = archive.file_name().unwrap().to_string_lossy();
    ExtractSpec {
        session: Arc::new(crate::archive_io::ArchiveSession::new(
            archive.to_path_buf(),
            crate::archive::kind_of(&name).unwrap(),
        )),
        take: Take::Whole,
        dest_dir: dest.to_path_buf(),
        ask_bytes: u64::MAX,
    }
}

/// Run it, answering the large question with `large`: every event and the end.
fn run_asked(spec: ExtractSpec, large: ConflictAnswer) -> (Vec<JobEvent>, OpReport) {
    let dest = spec.dest_dir.clone();
    let existed = dest.exists();
    let h = JobHandle::spawn_extract(spec);
    let mut events = Vec::new();
    let start = Instant::now();
    loop {
        for e in h.try_events() {
            match &e {
                JobEvent::Large { .. } => {
                    assert_eq!(dest.exists(), existed, "asked before anything is made");
                    h.answer(large);
                }
                JobEvent::Conflict { .. } => h.answer(ConflictAnswer::Skip),
                JobEvent::Finished { report } => {
                    let report = report.clone();
                    return (events, report);
                }
                _ => {}
            }
            events.push(e);
        }
        assert!(start.elapsed() < Duration::from_secs(30), "timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn run_it(spec: ExtractSpec) -> OpReport {
    run_asked(spec, ConflictAnswer::Cancel).1
}

fn failure(report: &OpReport) -> &str {
    match &report.outcome {
        OpOutcome::Failed(why) => why,
        other => panic!("{other:?}"),
    }
}

/// Every file and folder below `root`, sorted, with `/`.
fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let rel = e.path().strip_prefix(root).unwrap().to_path_buf();
            let rel: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
            let mut rel = rel.join("/");
            if e.path().is_dir() {
                rel.push('/');
                todo.push(e.path());
            }
            out.push(rel);
        }
    }
    out.sort();
    out
}

const NESTED: [&str; 3] = ["top.txt", "d/한 글's.txt", "d/e/deep.txt"];
const WRITTEN: [&str; 5] = ["d/", "d/e/", "d/e/deep.txt", "d/한 글's.txt", "top.txt"];

#[test]
fn a_whole_zip_or_tar_gz_lands_in_a_new_folder() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a b.zip");
    zip_at(&zip, &NESTED);
    let tgz = t.path().join("c.tar.gz");
    tar_gz_at(&tgz, &NESTED);
    for (archive, out) in [(zip, "out z"), (tgz, "out t")] {
        let dest = t.path().join(out);
        let report = run_it(spec(&archive, &dest));
        assert_eq!(report.outcome, OpOutcome::Done, "{out}");
        assert_eq!(tree(&dest), WRITTEN, "{out}");
        assert_eq!(report.done_sources, [archive], "{out}");
        assert_eq!(report.skipped, 0);
    }
}

#[test]
fn the_top_folder_of_the_same_name_is_peeled() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["a/x", "a/s/y", "__MACOSX/a/._x", "._a"]);
    let dest = t.path().join("a");
    assert_eq!(run_it(spec(&zip, &dest)).outcome, OpOutcome::Done);
    assert_eq!(tree(&dest), ["s/", "s/y", "x"]);
    // an empty folder of its own name is the folder made, and it stays
    let zip = t.path().join("e.zip");
    zip_at(&zip, &["e/"]);
    let dest = t.path().join("e");
    let report = run_it(spec(&zip, &dest));
    assert_eq!(report.outcome, OpOutcome::Done);
    assert_eq!(report.done_sources, [zip]);
    assert_eq!(tree(&dest), Vec::<String>::new());
}

/// Someone makes the folder while the question waits for an answer.
#[test]
fn a_folder_that_appears_during_the_question_is_not_taken_for_a_new_one() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["a/x"]);
    let dest = t.path().join("others");
    let mut s = spec(&zip, &dest);
    s.ask_bytes = 1;
    let h = JobHandle::spawn_extract(s);
    let start = Instant::now();
    let report = 'end: loop {
        for e in h.try_events() {
            match e {
                JobEvent::Large { .. } => {
                    fs::create_dir(&dest).unwrap();
                    fs::write(dest.join("x"), "mine").unwrap();
                    h.answer(ConflictAnswer::Overwrite);
                }
                JobEvent::Conflict { .. } => h.answer(ConflictAnswer::Skip),
                JobEvent::Finished { report } => break 'end report,
                _ => {}
            }
        }
        assert!(start.elapsed() < Duration::from_secs(30), "timeout");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(report.outcome, OpOutcome::Done);
    assert_eq!(tree(&dest), ["a/", "a/x", "x"]);
    assert_eq!(fs::read_to_string(dest.join("x")).unwrap(), "mine");
}

/// The archive's folder goes into a folder that has other things in it: its
/// files are not strewn among them.
#[test]
fn an_existing_folder_gets_the_archives_folder_not_its_files() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["a/x", "a/y"]);
    let dest = t.path().join("others");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("x"), "mine").unwrap();
    let report = run_it(spec(&zip, &dest));
    assert_eq!(report.outcome, OpOutcome::Done);
    assert_eq!(tree(&dest), ["a/", "a/x", "a/y", "x"]);
    assert_eq!(fs::read_to_string(dest.join("x")).unwrap(), "mine");
    // a new folder of any name is the archive's folder
    let dest = t.path().join("a (2)");
    assert_eq!(run_it(spec(&zip, &dest)).outcome, OpOutcome::Done);
    assert_eq!(tree(&dest), ["x", "y"]);
}

#[test]
fn the_folder_is_made_only_after_yes_to_the_large_question() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["x"]);
    let dest = t.path().join("out");
    let mut s = spec(&zip, &dest);
    s.ask_bytes = 1;
    let (events, report) = run_asked(s.clone(), ConflictAnswer::Cancel);
    assert!(events.iter().any(|e| matches!(e, JobEvent::Large { .. })));
    assert_eq!(report.outcome, OpOutcome::Cancelled);
    assert!(!dest.exists());
    let (_, report) = run_asked(s, ConflictAnswer::Overwrite);
    assert_eq!(report.outcome, OpOutcome::Done);
    assert_eq!(tree(&dest), ["x"]);
}

#[test]
fn a_cancelled_unpack_leaves_no_empty_folder() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["x", "y"]);
    let dest = t.path().join("out");
    let spec = spec(&zip, &dest);
    // stopped before the first entry is written
    let h = JobHandle::spawn_worker(false, None, move |w| {
        w.cancel.store(true, Ordering::Relaxed);
        run_extract(&spec, w)
    });
    let start = Instant::now();
    loop {
        let end = h.try_events().into_iter().find_map(|e| match e {
            JobEvent::Finished { report } => Some(report),
            _ => None,
        });
        if let Some(report) = end {
            assert_eq!(report.outcome, OpOutcome::Cancelled);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!dest.exists());
}

#[test]
fn an_existing_folder_is_used_and_never_removed() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("locked.zip");
    zip_at(&zip, &["x"]);
    let dest = t.path().join("there");
    fs::create_dir(&dest).unwrap();
    let mut s = spec(&zip, &dest);
    s.ask_bytes = 1;
    assert_eq!(run_it(s).outcome, OpOutcome::Cancelled);
    assert!(dest.is_dir(), "it was there before");
    // an existing file is asked about, as for F5
    fs::write(dest.join("x"), "old").unwrap();
    let (events, report) = run_asked(spec(&zip, &dest), ConflictAnswer::Cancel);
    drop(events);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.done_sources, Vec::<PathBuf>::new());
    assert_eq!(fs::read_to_string(dest.join("x")).unwrap(), "old");
}

#[test]
fn a_missing_parent_or_a_file_in_the_way_changes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["x"]);
    let report = run_it(spec(&zip, &t.path().join("없는 폴더/out")));
    assert!(failure(&report).contains("없는 폴더"), "{report:?}");
    assert!(!t.path().join("없는 폴더").exists());
    let file = t.path().join("그 파일");
    fs::write(&file, "keep").unwrap();
    let report = run_it(spec(&zip, &file));
    assert!(failure(&report).contains("그 파일"), "{report:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "keep");
}

#[test]
fn an_empty_or_broken_archive_makes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("empty.zip");
    zip_at(&zip, &[]);
    let dest = t.path().join("out");
    let report = run_it(spec(&zip, &dest));
    assert_eq!(failure(&report), "비어 있는 압축 파일");
    assert!(!dest.exists());
    fs::write(&zip, "not a zip").unwrap();
    failure(&run_it(spec(&zip, &dest)));
    assert!(!dest.exists());
}

#[test]
fn an_all_encrypted_zip_says_what_it_skipped_and_leaves_no_folder() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("locked.zip");
    zip_at(&zip, &["secret.txt"]);
    // the "encrypted" bit, in the local and in the central header
    let mut bytes = fs::read(&zip).unwrap();
    for i in 0..bytes.len() - 4 {
        match &bytes[i..i + 4] {
            b"PK\x03\x04" => bytes[i + 6] |= 1,
            b"PK\x01\x02" => bytes[i + 8] |= 1,
            _ => {}
        }
    }
    fs::write(&zip, bytes).unwrap();
    let dest = t.path().join("out");
    let report = run_it(spec(&zip, &dest));
    assert_eq!(report.skipped, 1, "{report:?}");
    assert!(report.warnings[0].contains("secret.txt"), "{report:?}");
    assert_eq!(report.done_sources, Vec::<PathBuf>::new());
    assert!(!dest.exists());
}

#[test]
fn an_entry_with_dot_dot_stays_inside_and_is_told() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["../escaped", "ok"]);
    let dest = t.path().join("in/out");
    fs::create_dir(t.path().join("in")).unwrap();
    let report = run_it(spec(&zip, &dest));
    assert_eq!(report.outcome, OpOutcome::Done);
    assert_eq!(tree(&t.path().join("in")), ["out/", "out/ok"]);
    assert!(!t.path().join("escaped").exists());
    assert_eq!(report.skipped, 1, "{report:?}");
    assert!(!report.warnings.is_empty());
    assert_eq!(report.done_sources, Vec::<PathBuf>::new());
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_is_that_folder() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    zip_at(&zip, &["x"]);
    let real = t.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = t.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(run_it(spec(&zip, &link)).outcome, OpOutcome::Done);
    assert_eq!(tree(&real), ["x"]);
    // one that leads nowhere is in the way
    let dangling = t.path().join("dangling");
    std::os::unix::fs::symlink(t.path().join("gone"), &dangling).unwrap();
    failure(&run_it(spec(&zip, &dangling)));
    assert!(!t.path().join("gone").exists());
}
