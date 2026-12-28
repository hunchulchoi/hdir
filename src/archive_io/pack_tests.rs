//! HDIR-467: sources that change size while an archive is made of them.

use super::*;

const BIG: usize = 300_000;

/// Make an archive of `sources`, calling `meanwhile` with each name (and the
/// bytes read so far) as it is read.
fn create(
    dest: &Path,
    sources: &[PathBuf],
    kind: Kind,
    meanwhile: impl FnMut(&str, u64),
) -> Result<Option<PackReport>, String> {
    create_archive(
        dest,
        sources,
        kind,
        false,
        &AtomicBool::new(false),
        meanwhile,
    )
}

/// The files in an archive and what each holds.
fn contents(path: &Path, kind: Kind) -> Vec<(String, Vec<u8>)> {
    let file = File::open(path).unwrap();
    let mut out = Vec::new();
    let mut add = |name: String, r: &mut dyn Read| {
        let mut bytes = Vec::new();
        r.read_to_end(&mut bytes).unwrap();
        out.push((name, bytes));
    };
    if kind == Kind::Zip {
        let mut z = zip::ZipArchive::new(file).unwrap();
        for i in 0..z.len() {
            let mut f = z.by_index(i).unwrap();
            if f.is_file() {
                let name = f.name().unwrap().into_owned();
                add(name, &mut f);
            }
        }
    } else {
        let mut t = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for e in t.entries().unwrap() {
            let mut e = e.unwrap();
            if e.header().entry_type().is_file() {
                let name = e.path().unwrap().to_str().unwrap().to_string();
                add(name, &mut e);
            }
        }
    }
    out
}

fn grow(p: &Path) {
    let mut f = File::options().append(true).open(p).unwrap();
    f.write_all(b"more").unwrap();
}

fn shrink(p: &Path) {
    let f = File::options().write(true).open(p).unwrap();
    f.set_len(1).unwrap();
}

/// `a`, `b` and `c`, each of [`BIG`] bytes of its own letter.
fn three(dir: &Path) -> Vec<PathBuf> {
    ["a", "b", "c"]
        .map(|n| {
            let p = dir.join(n);
            fs::write(&p, n.repeat(BIG)).unwrap();
            p
        })
        .to_vec()
}

fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_str().unwrap().to_string())
        .collect();
    all.sort();
    all
}

fn changed(count: usize, first: &str) -> ChangedFiles {
    ChangedFiles {
        count,
        first: first.into(),
    }
}

/// `b` changes at its first piece: the archive is made, says so where `b` is
/// not whole, and has the files after it.
#[test]
fn a_file_that_changes_while_it_is_read_is_told_and_the_rest_goes_on() {
    type Case = (Kind, fn(&Path), ChangedFiles);
    let cases: [Case; 3] = [
        (Kind::TarGz, grow, changed(1, "b")),
        (Kind::Zip, shrink, changed(1, "b")),
        // stored to its new end: nothing is missing
        (Kind::Zip, grow, changed(0, "")),
    ];
    for (i, (kind, change, told)) in cases.into_iter().enumerate() {
        let t = tempfile::tempdir().unwrap();
        let sources = three(t.path());
        let dest = t.path().join("out");
        let mut done = false;
        let report = create(&dest, &sources, kind, |name, _| {
            if name == "b" && !done {
                done = true;
                change(&sources[1]);
            }
        })
        .unwrap()
        .unwrap();
        assert_eq!(report.changed, told, "case {i}");
        assert_eq!((report.entries, report.skipped), (3, 0), "case {i}");
        let got = contents(&dest, kind);
        assert_eq!(got.len(), 3, "case {i}");
        for (at, n) in [(0, "a"), (2, "c")] {
            assert_eq!(got[at].0, n, "case {i}");
            assert!(got[at].1 == n.repeat(BIG).as_bytes(), "case {i}: {n}");
        }
        let (name, b) = &got[1];
        assert_eq!(name, "b");
        let all = "b".repeat(BIG) + "more";
        assert!(all.as_bytes().starts_with(b), "case {i}");
        match i {
            0 => assert_eq!(b.len(), BIG),
            // what had been read, and it was more than what is left now
            1 => assert!((2..BIG).contains(&b.len()), "{}", b.len()),
            _ => assert_eq!(b.len(), BIG + 4),
        }
        let sum: usize = got.iter().map(|(_, bytes)| bytes.len()).sum();
        assert_eq!(report.bytes, sum as u64, "case {i}");
    }
}

/// The header of a tar already says how long the file is.
#[test]
fn a_tar_source_that_shrinks_while_it_is_read_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let sources = three(t.path());
    let dest = t.path().join("out");
    let r = create(&dest, &sources, Kind::TarGz, |name, _| {
        if name == "b" {
            shrink(&sources[1]);
        }
    });
    assert_eq!(r, Err(size_changed("b")));
    assert_eq!(names(t.path()), ["a", "b", "c"]);
}

/// On a thread of its own: one that does not stop is a failure, not a test
/// that never ends.
#[test]
fn a_cancel_in_the_middle_of_a_file_ends_and_leaves_nothing() {
    use std::sync::mpsc;
    for kind in [Kind::Zip, Kind::TarGz, Kind::SevenZ] {
        let t = tempfile::tempdir().unwrap();
        let sources = three(t.path());
        let dest = t.path().join("out");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let r = create_archive(&dest, &sources, kind, false, &cancel, |name, _| {
                if name == "b" {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
            let _ = tx.send(r);
        });
        let r = rx
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("{kind:?} goes on"));
        assert_eq!(r, Ok(None), "{kind:?}");
        assert_eq!(names(t.path()), ["a", "b", "c"], "{kind:?}");
    }
}

#[test]
fn a_file_that_changed_before_its_turn_is_stored_as_it_is_then() {
    for kind in [Kind::Zip, Kind::TarGz] {
        for (change, len) in [(grow as fn(&Path), BIG + 4), (shrink as fn(&Path), 1)] {
            let t = tempfile::tempdir().unwrap();
            let sources = three(t.path());
            let dest = t.path().join("out");
            let mut done = false;
            let report = create(&dest, &sources, kind, |name, _| {
                if name == "a" && !done {
                    done = true;
                    change(&sources[1]);
                }
            })
            .unwrap()
            .unwrap();
            assert_eq!(report.changed, changed(0, ""), "{kind:?} {len}");
            let got = contents(&dest, kind);
            assert_eq!(got[1].1.len(), len, "{kind:?}");
        }
    }
}

#[test]
fn the_changed_files_are_counted_and_the_first_is_named() {
    for (kind, change) in [
        (Kind::Zip, shrink as fn(&Path)),
        (Kind::TarGz, grow as fn(&Path)),
    ] {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("logs");
        fs::create_dir(&dir).unwrap();
        three(&dir);
        let mut seen = HashSet::new();
        let report = create(
            &t.path().join("out"),
            std::slice::from_ref(&dir),
            kind,
            |name, _| {
                if name != "logs/a" && seen.insert(name.to_string()) {
                    change(&t.path().join(name));
                }
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(report.changed, changed(2, "logs/b"), "{kind:?}");
    }
}

#[test]
fn the_progress_of_one_big_file_moves_while_it_is_read() {
    for kind in [Kind::Zip, Kind::TarGz] {
        let t = tempfile::tempdir().unwrap();
        let sources = three(t.path());
        let mut told = Vec::new();
        create(&t.path().join("out"), &sources, kind, |name, n| {
            told.push((name.to_string(), n));
        })
        .unwrap()
        .unwrap();
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            let of: Vec<u64> = told
                .iter()
                .filter(|(n, _)| n == name)
                .map(|(_, bytes)| *bytes)
                .collect();
            let (from, to) = ((i * BIG) as u64, ((i + 1) * BIG) as u64);
            assert!(of[0] > from && of[0] < to, "{kind:?} {name}: {of:?}");
            assert_eq!(of.last(), Some(&to), "{kind:?} {name}");
        }
        assert!(told.windows(2).all(|w| w[0].1 <= w[1].1), "{kind:?}");
    }
}

#[test]
fn control_characters_in_the_name_of_a_changed_file_are_not_said() {
    assert!(size_changed("a\u{1b}[31m.log").ends_with(": a?[31m.log"));
}
