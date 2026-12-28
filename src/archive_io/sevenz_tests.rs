//! HDIR-463: `.7z`. Everything is in temp folders.

use super::tests::Ctl;
use super::*;
use crate::archive::{NodeKind, plan_extract};
use crate::fs_ops::{ConflictAction, OpOutcome};
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
use std::sync::atomic::AtomicBool;

/// 2026-01-02 03:04:05 UTC, the date of the fixtures.
const DATED: u64 = 1_767_323_045;

pub(super) fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/archives")
        .join(name)
}

pub(super) fn index_of(p: &Path, kind: Kind) -> Index {
    read_index(p, kind, false, 1000).unwrap()
}

pub(super) fn names(idx: &Index, inner: &[&str]) -> Vec<String> {
    let inner: Vec<String> = inner.iter().map(|s| s.to_string()).collect();
    idx.children(&inner).unwrap().keys().cloned().collect()
}

/// Take `picked` of the top of the archive (all of it when empty) out to `dest`.
pub(super) fn unpack(
    p: &Path,
    kind: Kind,
    picked: &[&str],
    dest: &Path,
    ctl: &mut Ctl,
    limits: &Limits,
) -> OpReport {
    let idx = read_index(p, kind, cfg!(windows), 1000).unwrap();
    let picked: Vec<String> = match picked {
        [] => idx.children(&[]).unwrap().keys().cloned().collect(),
        _ => picked.iter().map(|s| s.to_string()).collect(),
    };
    let plan = plan_extract(&idx, &[], &picked, cfg!(windows));
    extract(p, kind, &plan, dest, false, ctl, limits)
}

/// Every file and folder under `dir`, `/`-separated.
pub(super) fn tree(dir: &Path) -> Vec<String> {
    fn walk(at: &Path, rel: &str, out: &mut Vec<String>) {
        for e in fs::read_dir(at).unwrap() {
            let e = e.unwrap();
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &format!("{name}/"), out);
                out.push(format!("{name}/"));
            } else {
                out.push(name);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// A 7z made with the library's writer, one block for each file; `None` is a
/// folder.
fn made(path: &Path, items: &[(&str, Option<&[u8]>)]) {
    let mut w = ArchiveWriter::new(File::create(path).unwrap()).unwrap();
    for (name, data) in items {
        match data {
            Some(d) => w
                .push_archive_entry(ArchiveEntry::new_file(name), (!d.is_empty()).then_some(*d))
                .map(|_| ()),
            None => w
                .push_archive_entry::<&[u8]>(ArchiveEntry::new_directory(name), None)
                .map(|_| ()),
        }
        .unwrap();
    }
    w.finish().unwrap();
}

/// One solid block of `files`.
fn solid(path: &Path, files: &[(&str, &[u8])]) {
    let mut w = ArchiveWriter::new(File::create(path).unwrap()).unwrap();
    let entries = files.iter().map(|f| ArchiveEntry::new_file(f.0)).collect();
    let readers = files.iter().map(|f| SourceReader::new(f.1)).collect();
    w.push_archive_entries(entries, readers).unwrap();
    w.finish().unwrap();
}

fn crc(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

/// A file of a hand-made 7z: its packed bytes and what the header claims.
struct Raw<'a> {
    name: &'a str,
    packed: &'a [u8],
    size: u64,
    crc: u32,
    method: &'a [u8],
    props: &'a [u8],
}

impl<'a> Raw<'a> {
    /// Stored as it is, told truthfully.
    fn stored(name: &'a str, data: &'a [u8]) -> Self {
        Raw {
            name,
            packed: data,
            size: data.len() as u64,
            crc: crc(data),
            method: &[0],
            props: &[],
        }
    }
}

fn num(v: u64) -> Vec<u8> {
    [&[0xffu8][..], &v.to_le_bytes()].concat()
}

/// The start of a 7z around `header` at `offset` after it.
fn start(offset: u64, size: u64, header_crc: u32) -> Vec<u8> {
    let next = [
        &offset.to_le_bytes()[..],
        &size.to_le_bytes(),
        &header_crc.to_le_bytes(),
    ]
    .concat();
    [
        &[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, 0, 4][..],
        &crc(&next).to_le_bytes(),
        &next,
    ]
    .concat()
}

fn raw7z(files: &[Raw]) -> Vec<u8> {
    let n = files.len() as u64;
    let mut h = vec![0x01, 0x04, 0x06];
    h.extend([num(0), num(n)].concat());
    h.push(0x09);
    files
        .iter()
        .for_each(|f| h.extend(num(f.packed.len() as u64)));
    h.extend([0x00, 0x07, 0x0b]);
    h.extend(num(n));
    h.push(0);
    for f in files {
        h.extend(num(1));
        let with_props = if f.props.is_empty() { 0 } else { 0x20 };
        h.push(f.method.len() as u8 | with_props);
        h.extend(f.method);
        if !f.props.is_empty() {
            h.extend(num(f.props.len() as u64));
            h.extend(f.props);
        }
    }
    h.push(0x0c);
    files.iter().for_each(|f| h.extend(num(f.size)));
    h.extend([0x00, 0x08, 0x0a, 0x01]);
    files.iter().for_each(|f| h.extend(f.crc.to_le_bytes()));
    h.extend([0x00, 0x00, 0x05]);
    h.extend(num(n));
    let mut names = Vec::new();
    for f in files {
        for u in f.name.encode_utf16().chain([0]) {
            names.extend(u.to_le_bytes());
        }
    }
    h.push(0x11);
    h.extend(num(names.len() as u64 + 1));
    h.push(0);
    h.extend(names);
    h.extend([0x00, 0x00]);
    let data: Vec<u8> = files.iter().flat_map(|f| f.packed.to_vec()).collect();
    let mut out = start(data.len() as u64, h.len() as u64, crc(&h));
    out.extend(data);
    out.extend(h);
    out
}

fn write(t: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = t.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn a_solid_7z_of_7zip_is_listed_with_its_folder_link_and_times() {
    let idx = index_of(&fixture("solid.7z"), Kind::SevenZ);
    assert_eq!(
        names(&idx, &[]),
        [
            "empty.txt",
            "link",
            "numbers.txt",
            "폴더 a",
            "한글 파일.txt"
        ]
    );
    assert_eq!(names(&idx, &["폴더 a"]), ["b.txt"]);
    let node = idx.node(&[], "한글 파일.txt").unwrap();
    assert_eq!((node.kind, node.size), (NodeKind::File, 17));
    assert_eq!(node.mtime.map(secs), Some(DATED));
    assert_eq!(node.mode, 0o644);
    assert_eq!(idx.node(&[], "link").unwrap().kind, NodeKind::Link);
    assert_eq!(idx.node(&[], "empty.txt").unwrap().size, 0);
    assert_eq!(idx.unsafe_skipped, 0);
}

#[test]
fn a_solid_7z_of_7zip_unpacks_without_making_its_link() {
    let t = tempfile::tempdir().unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(
        &fixture("solid.7z"),
        Kind::SevenZ,
        &[],
        t.path(),
        &mut ctl,
        &Limits::default(),
    );
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert_eq!(r.skipped, 1, "the link: {:?}", r.warnings);
    assert_eq!(
        tree(t.path()),
        [
            "empty.txt",
            "numbers.txt",
            "폴더 a/",
            "폴더 a/b.txt",
            "한글 파일.txt"
        ]
    );
    let at = |n: &str| fs::read(t.path().join(n)).unwrap();
    assert_eq!(at("한글 파일.txt"), b"hello egg and 7z\n");
    assert_eq!(at("폴더 a/b.txt"), b"inside the folder\n");
    assert_eq!(at("empty.txt"), b"");
    let numbers: String = (1..=200).map(|n| format!("{n}\n")).collect();
    assert_eq!(at("numbers.txt"), numbers.as_bytes());
    let m = fs::metadata(t.path().join("numbers.txt")).unwrap();
    assert_eq!(secs(m.modified().unwrap()), DATED);
}

#[test]
fn one_file_late_in_a_solid_block_is_taken_alone() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("s.7z");
    let big = vec![b'x'; 300_000];
    solid(
        &p,
        &[("a", &big), ("b", b"two"), ("c", &big), ("d", b"four")],
    );
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(
        &p,
        Kind::SevenZ,
        &["d", "b"],
        &dest,
        &mut ctl,
        &Limits::default(),
    );
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert_eq!(tree(&dest), ["b", "d"]);
    assert_eq!(fs::read(dest.join("d")).unwrap(), b"four");
    assert_eq!(ctl.bytes, 7);
}

#[test]
fn a_locked_file_is_listed_and_refused() {
    let p = fixture("locked.7z");
    let idx = index_of(&p, Kind::SevenZ);
    assert!(idx.node(&[], "한글 파일.txt").unwrap().encrypted);
    let t = tempfile::tempdir().unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(
        &p,
        Kind::SevenZ,
        &[],
        t.path(),
        &mut ctl,
        &Limits::default(),
    );
    assert_eq!((r.skipped, tree(t.path()).len()), (1, 0), "{r:?}");
    assert!(r.warnings[0].contains(&encrypted_msg()), "{:?}", r.warnings);
    let out = t.path().join("o");
    let e = extract_head(&p, Kind::SevenZ, 0, 100, &out).unwrap_err();
    assert_eq!(e, encrypted_msg());
}

#[test]
fn a_hidden_list_has_a_message_of_its_own() {
    let e = read_index(&fixture("hidden.7z"), Kind::SevenZ, false, 100).unwrap_err();
    assert_eq!(e, sevenz::hidden_list_msg());
}

#[test]
fn the_head_of_a_file_is_read_and_cancel_stops_it() {
    let t = tempfile::tempdir().unwrap();
    let p = fixture("solid.7z");
    let idx = index_of(&p, Kind::SevenZ);
    let folder = vec!["폴더 a".to_string()];
    let at = |inner: &[String], n: &str| idx.node(inner, n).unwrap().ordinal.unwrap();
    let out = t.path().join("o");
    extract_head(&p, Kind::SevenZ, at(&folder, "b.txt"), 6, &out).unwrap();
    assert_eq!(fs::read(&out).unwrap(), b"inside");
    extract_head(&p, Kind::SevenZ, at(&[], "empty.txt"), 6, &out).unwrap();
    assert_eq!(fs::read(&out).unwrap(), b"");
    for name in ["link", "폴더 a"] {
        let e = extract_head(&p, Kind::SevenZ, at(&[], name), 6, &out).unwrap_err();
        assert_eq!(e, not_a_file_msg(), "{name}");
    }
    let stop = AtomicBool::new(true);
    let e = extract_head_cancellable(&p, Kind::SevenZ, at(&folder, "b.txt"), 6, &out, &stop)
        .unwrap_err();
    assert!(e.contains(&cancelled_msg()), "{e}");
}

#[test]
fn hostile_names_of_a_7z_are_left_out() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("h.7z");
    made(
        &p,
        &[
            ("../up", Some(b"1")),
            ("/abs", Some(b"2")),
            ("a/../../b", Some(b"3")),
            ("..\\win", Some(b"4")),
            ("ok", Some(b"5")),
        ],
    );
    let idx = index_of(&p, Kind::SevenZ);
    assert_eq!(
        (names(&idx, &[]), idx.unsafe_skipped),
        (vec!["ok".to_string()], 4)
    );
    let dest = t.path().join("in/out");
    fs::create_dir_all(&dest).unwrap();
    let mut ctl = Ctl::default();
    unpack(&p, Kind::SevenZ, &[], &dest, &mut ctl, &Limits::default());
    assert_eq!(tree(t.path()), ["h.7z", "in/", "in/out/", "in/out/ok"]);
    let p = t.path().join("w.7z");
    made(&p, &[("C:\\x", Some(b"1")), ("ok", Some(b"2"))]);
    let idx = read_index(&p, Kind::SevenZ, true, 100).unwrap();
    assert_eq!(
        (names(&idx, &[]), idx.unsafe_skipped),
        (vec!["ok".to_string()], 1)
    );
}

#[test]
fn a_broken_7z_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let whole = raw7z(&[Raw::stored("a", b"hello")]);
    let p = write(t.path(), "ok.7z", &whole);
    assert_eq!(names(&index_of(&p, Kind::SevenZ), &[]), ["a"]);
    for (name, bytes) in [
        ("cut.7z", whole[..whole.len() - 9].to_vec()),
        ("short.7z", whole[..20].to_vec()),
        (
            "junk.7z",
            b"not a 7z at all, but long enough to look".to_vec(),
        ),
        ("empty.7z", Vec::new()),
        // a header that claims to be bigger than any sensible one
        ("huge.7z", start(0, u64::MAX / 2, 0)),
        ("far.7z", start(u64::MAX - 4, 10, 0)),
    ] {
        let p = write(t.path(), name, &bytes);
        let e = read_index(&p, Kind::SevenZ, false, 100).unwrap_err();
        assert!(!e.is_empty(), "{name}");
    }
}

#[test]
fn a_header_that_claims_a_huge_count_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let h = [&[0x01u8, 0x05][..], &num(1 << 40), &[0, 0]].concat();
    let bytes = [start(0, h.len() as u64, crc(&h)), h].concat();
    let p = write(t.path(), "n.7z", &bytes);
    assert!(read_index(&p, Kind::SevenZ, false, 100).is_err());
}

#[test]
fn a_huge_dictionary_is_refused_for_memory() {
    let t = tempfile::tempdir().unwrap();
    // LZMA2 property 40: a dictionary of 4 GiB, and data that says it is as long
    let file = Raw {
        name: "a",
        packed: &[0],
        size: 8 << 30,
        crc: 0,
        method: &[0x21],
        props: &[40],
    };
    let p = write(t.path(), "d.7z", &raw7z(&[file]));
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(&p, Kind::SevenZ, &[], &dest, &mut ctl, &Limits::default());
    assert!(tree(&dest).is_empty(), "{r:?}");
    assert!(
        r.warnings.iter().any(|w| w.contains(&memory_msg())),
        "{r:?}"
    );
    let e = extract_head(&p, Kind::SevenZ, 0, 10, &t.path().join("o")).unwrap_err();
    assert!(e.contains(&memory_msg()), "{e}");
}

#[test]
fn a_method_that_is_not_built_in_is_named() {
    let t = tempfile::tempdir().unwrap();
    let file = Raw {
        method: &[0x04, 0xf7, 0x11, 0x01],
        ..Raw::stored("a", b"hello")
    };
    let p = write(t.path(), "z.7z", &raw7z(&[file, Raw::stored("b", b"fine")]));
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(&p, Kind::SevenZ, &[], &dest, &mut ctl, &Limits::default());
    assert_eq!(
        (r.outcome.clone(), tree(&dest)),
        (OpOutcome::Done, vec!["b".to_string()])
    );
    assert!(r.warnings[0].contains("ZSTD"), "{:?}", r.warnings);
}

#[test]
fn a_wrong_crc_or_a_wrong_size_leaves_no_file() {
    let t = tempfile::tempdir().unwrap();
    let wrong_crc = Raw {
        crc: 1,
        ..Raw::stored("a", b"hello")
    };
    let too_much = Raw {
        size: 3,
        crc: crc(b"hel"),
        ..Raw::stored("a", b"hello")
    };
    let too_little = Raw {
        size: 9,
        ..Raw::stored("a", b"hello")
    };
    for (name, file) in [
        ("c.7z", wrong_crc),
        ("m.7z", too_much),
        ("l.7z", too_little),
    ] {
        let p = write(t.path(), name, &raw7z(&[file]));
        let dest = t.path().join(format!("{name}.out"));
        fs::create_dir(&dest).unwrap();
        let mut ctl = Ctl::default();
        let r = unpack(&p, Kind::SevenZ, &[], &dest, &mut ctl, &Limits::default());
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{name}: {r:?}");
        assert!(tree(&dest).is_empty(), "{name}: {:?}", tree(&dest));
    }
}

#[test]
fn too_high_a_ratio_stops_it() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("bomb.7z");
    let zeros = vec![0u8; 8 << 20];
    made(&p, &[("z", Some(&zeros))]);
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let limits = Limits {
        max_ratio_lzma: 10,
        ..Limits::default()
    };
    let mut ctl = Ctl::default();
    let r = unpack(&p, Kind::SevenZ, &[], &dest, &mut ctl, &limits);
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert!(tree(&dest).is_empty());
}

#[test]
fn what_is_there_is_asked_about_and_the_archive_is_never_written_over() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("self.7z");
    made(&p, &[("self.7z", Some(b"bad")), ("x", Some(b"new"))]);
    let before = fs::read(&p).unwrap();
    fs::write(t.path().join("x"), "old").unwrap();
    for (answer, x) in [
        (ConflictAction::Skip, "old"),
        (ConflictAction::Overwrite, "new"),
    ] {
        let mut ctl = Ctl {
            answer: Some(answer),
            ..Ctl::default()
        };
        unpack(
            &p,
            Kind::SevenZ,
            &[],
            t.path(),
            &mut ctl,
            &Limits::default(),
        );
        assert_eq!(fs::read_to_string(t.path().join("x")).unwrap(), x);
        assert_eq!(fs::read(&p).unwrap(), before);
    }
    assert_eq!(tree(t.path()), ["self.7z", "x"]);
}

#[test]
fn a_cancel_while_skipping_leaves_nothing() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("s.7z");
    solid(&p, &[("a", &[b'a'; 100_000]), ("b", b"two")]);
    let dest = t.path().join("out");
    fs::create_dir(&dest).unwrap();
    let mut ctl = Ctl {
        cancel: true,
        ..Ctl::default()
    };
    let r = unpack(
        &p,
        Kind::SevenZ,
        &["b"],
        &dest,
        &mut ctl,
        &Limits::default(),
    );
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
    assert!(tree(&dest).is_empty());
}

#[test]
fn a_quick_look_refuses_too_many_entries_and_stops() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("m.7z");
    made(
        &p,
        &[("a", Some(b"1")), ("b", Some(b"2")), ("c", Some(b"3"))],
    );
    assert!(read_index_until(&p, Kind::SevenZ, false, 2, &|| false).is_err());
    assert!(read_index_until(&p, Kind::SevenZ, false, 9, &|| true).is_err());
    let idx = read_index_until(&p, Kind::SevenZ, false, 9, &|| false).unwrap();
    assert_eq!(idx.seen, 3);
}

#[test]
fn a_panic_of_a_library_is_an_error_of_the_archive() {
    let e = guarded::<()>(Path::new("x.7z"), || panic!("boom")).unwrap_err();
    assert!(e.contains("x.7z"), "{e}");
}

fn create(dest: &Path, sources: &[PathBuf], cancel: bool) -> Result<Option<PackReport>, String> {
    let cancel = AtomicBool::new(cancel);
    create_archive(dest, sources, Kind::SevenZ, false, &cancel, |_, _| {})
}

#[test]
fn a_made_7z_holds_names_folders_empty_things_modes_and_times() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src 폴더");
    fs::create_dir_all(src.join("빈 폴더")).unwrap();
    fs::create_dir_all(src.join("d")).unwrap();
    fs::write(src.join("d/it's 한 글.txt"), "quote").unwrap();
    fs::write(src.join("d/empty"), "").unwrap();
    fs::write(src.join("run"), "#!/bin/sh\n").unwrap();
    let dated = UNIX_EPOCH + Duration::from_secs(DATED);
    File::options()
        .write(true)
        .open(src.join("run"))
        .unwrap()
        .set_modified(dated)
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(src.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("run", src.join("l")).unwrap();
    }
    let lone = t.path().join("lone.txt");
    fs::write(&lone, "alone").unwrap();
    let dest = t.path().join("out.7z");
    let r = create(&dest, &[src.clone(), lone], false).unwrap().unwrap();
    assert_eq!(r.skipped, usize::from(cfg!(unix)));
    assert_eq!(r.entries, 7);
    let idx = index_of(&dest, Kind::SevenZ);
    assert_eq!(names(&idx, &[]), ["lone.txt", "src 폴더"]);
    assert_eq!(names(&idx, &["src 폴더"]), ["d", "run", "빈 폴더"]);
    assert_eq!(names(&idx, &["src 폴더", "d"]), ["empty", "it's 한 글.txt"]);
    let top = vec!["src 폴더".to_string()];
    let run = idx.node(&top, "run").unwrap();
    assert_eq!(run.mtime.map(secs), Some(DATED));
    if cfg!(unix) {
        assert_eq!(run.mode, 0o755);
    }
    assert_eq!(idx.node(&top, "빈 폴더").unwrap().kind, NodeKind::Dir);
    let out = t.path().join("x");
    fs::create_dir(&out).unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(&dest, Kind::SevenZ, &[], &out, &mut ctl, &Limits::default());
    assert_eq!(
        (r.outcome.clone(), r.skipped),
        (OpOutcome::Done, 0),
        "{r:?}"
    );
    assert_eq!(
        tree(&out),
        [
            "lone.txt",
            "src 폴더/",
            "src 폴더/d/",
            "src 폴더/d/empty",
            "src 폴더/d/it's 한 글.txt",
            "src 폴더/run",
            "src 폴더/빈 폴더/",
        ]
    );
    assert_eq!(
        fs::read(out.join("src 폴더/d/it's 한 글.txt")).unwrap(),
        b"quote"
    );
}

#[test]
fn a_cancelled_7z_leaves_nothing() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("big");
    fs::write(&src, vec![b'x'; 300_000]).unwrap();
    let dest = t.path().join("out.7z");
    assert_eq!(create(&dest, std::slice::from_ref(&src), true), Ok(None));
    // and one cancelled while the file is read
    let cancel = AtomicBool::new(false);
    let r = create_archive(&dest, &[src], Kind::SevenZ, false, &cancel, |_, _| {
        cancel.store(true, Ordering::Relaxed);
    });
    assert_eq!(r, Ok(None));
    assert_eq!(tree(t.path()), ["big"]);
}

#[test]
fn solid_blocks_of_a_made_7z_stay_small() {
    assert_eq!(
        sevenz::blocks(&[10, 20, 80, 5, 200, 0, 1], 100),
        [0..2, 2..4, 4..5, 5..7]
    );
    assert_eq!(
        sevenz::blocks(&[], 100),
        Vec::<std::ops::Range<usize>>::new()
    );
}

/// LZMA packs far better than deflate: a 7z of hdir's own of a file of zeros
/// is unpacked whole, and what no LZMA could make is still refused.
#[test]
fn a_very_compressible_7z_unpacks_and_a_bomb_does_not() {
    const SIZE: u64 = 2 << 20;
    let t = tempfile::tempdir().unwrap();
    let zeros = t.path().join("zeros");
    File::create(&zeros).unwrap().set_len(SIZE).unwrap();
    let p = t.path().join("z.7z");
    create(&p, std::slice::from_ref(&zeros), false).unwrap();
    let packed = fs::metadata(&p).unwrap().len();
    assert!(SIZE / packed > crate::archive::MAX_RATIO, "{packed}");
    let out = t.path().join("out");
    fs::create_dir(&out).unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(&p, Kind::SevenZ, &[], &out, &mut ctl, &Limits::default());
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert_eq!(fs::metadata(out.join("zeros")).unwrap().len(), SIZE);

    // bzip2 shrinks zeros far further
    let bomb = t.path().join("bomb.7z");
    let mut w = ArchiveWriter::new(File::create(&bomb).unwrap()).unwrap();
    w.set_content_methods(vec![sevenz_rust2::EncoderMethod::BZIP2.into()]);
    w.push_archive_entry(
        ArchiveEntry::new_file("z"),
        Some(File::open(&zeros).unwrap()),
    )
    .unwrap();
    w.finish().unwrap();
    let packed = fs::metadata(&bomb).unwrap().len();
    assert!(SIZE / packed > crate::archive::MAX_RATIO_LZMA, "{packed}");
    let out = t.path().join("out2");
    fs::create_dir(&out).unwrap();
    let mut ctl = Ctl::default();
    let r = unpack(&bomb, Kind::SevenZ, &[], &out, &mut ctl, &Limits::default());
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert!(tree(&out).is_empty());
}

/// Make a 7z of `sources`, calling `meanwhile` with each name as it is read.
fn create_meanwhile(
    dest: &Path,
    sources: &[PathBuf],
    mut meanwhile: impl FnMut(&str),
) -> Result<Option<PackReport>, String> {
    let cancel = AtomicBool::new(false);
    create_archive(dest, sources, Kind::SevenZ, false, &cancel, |name, _| {
        meanwhile(name)
    })
}

#[test]
fn a_source_that_changes_size_while_it_is_read_is_an_error() {
    let grow = |p: &Path| {
        let mut f = File::options().append(true).open(p).unwrap();
        f.write_all(b"more").unwrap();
    };
    let shrink = |p: &Path| {
        let f = File::options().write(true).open(p).unwrap();
        f.set_len(1).unwrap();
    };
    let big = vec![b'a'; 300_000];
    // (the file read, what it holds, the file changed while it is read, how)
    type Case<'a> = (&'a str, &'a [u8], &'a str, &'a dyn Fn(&Path));
    let cases: [Case; 5] = [
        ("grown while read", &big, "a", &grow),
        ("grown before its turn", &big, "b", &grow),
        ("empty, grown", b"", "b", &grow),
        ("shrunk while read", &big, "a", &shrink),
        ("shrunk before its turn", &big, "b", &shrink),
    ];
    for (case, second, changed, change) in cases {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&a, &big).unwrap();
        fs::write(&b, second).unwrap();
        let target = t.path().join(changed);
        let mut done = false;
        let r = create_meanwhile(&t.path().join("out.7z"), &[a, b], |name| {
            // once, at the first piece of `a`
            if name == "a" && !done {
                done = true;
                change(&target);
            }
        });
        let e = r.expect_err(case);
        let said = crate::tr!(
            "압축 중 파일 크기가 바뀜: {}",
            "File changed size while it was read: {}",
            changed
        );
        assert_eq!(e, said, "{case}");
        assert_eq!(tree(t.path()), ["a", "b"], "{case}");
    }
}

#[test]
fn a_panic_while_a_7z_is_made_leaves_nothing() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("a");
    fs::write(&src, "data").unwrap();
    let r = create_meanwhile(&t.path().join("out.7z"), &[src], |_| panic!("boom"));
    assert!(r.unwrap_err().contains("out.7z"));
    assert_eq!(tree(t.path()), ["a"]);
}
