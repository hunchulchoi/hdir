//! HDIR-463: `.egg`. Everything is in temp folders.

use super::sevenz_tests::{fixture, index_of, names, tree, unpack};
use super::tests::Ctl;
use super::*;
use crate::archive::NodeKind;
use crate::fs_ops::OpOutcome;
use crate::fs_ops::{ConflictAction, OpControl};
use std::io::Cursor;
use std::sync::atomic::AtomicBool;

const DATED: u64 = 1_767_323_045;

const END: u32 = 0x08E2_8222;

fn crc(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

/// An entry of a hand-made EGG: its bytes and what the headers claim.
#[derive(Clone)]
struct E<'a> {
    name: &'a str,
    data: &'a [u8],
    size: u64,
    /// The block: `None` for an entry without one.
    block: Option<Block>,
    dir: bool,
    locked: bool,
}

#[derive(Clone, Copy)]
struct Block {
    method: u8,
    size: u32,
    packed: u32,
    crc: u32,
}

impl<'a> E<'a> {
    /// Stored as it is, told truthfully.
    fn stored(name: &'a str, data: &'a [u8]) -> Self {
        let n = data.len() as u32;
        E {
            name,
            data,
            size: data.len() as u64,
            block: (n > 0).then_some(Block {
                method: 0,
                size: n,
                packed: n,
                crc: crc(data),
            }),
            dir: false,
            locked: false,
        }
    }

    fn folder(name: &'a str) -> Self {
        E {
            dir: true,
            ..E::stored(name, b"")
        }
    }
}

fn head(id: u32) -> Vec<u8> {
    [
        &b"EGGA"[..],
        &0x0100u16.to_le_bytes(),
        &id.to_le_bytes(),
        &0u32.to_le_bytes(),
    ]
    .concat()
}

/// A sub header: its sign, flags, size and bytes.
fn part(sign: u32, data: &[u8]) -> Vec<u8> {
    [
        &sign.to_le_bytes()[..],
        &[0],
        &(data.len() as u16).to_le_bytes(),
        data,
    ]
    .concat()
}

fn egg(entries: &[E], solid: bool) -> Vec<u8> {
    let mut out = head(7);
    if solid {
        out.extend(part(0x24E5_A060, &[]));
    }
    out.extend(END.to_le_bytes());
    for (id, e) in entries.iter().enumerate() {
        out.extend(0x0A85_90E3u32.to_le_bytes());
        out.extend((id as u32).to_le_bytes());
        out.extend(e.size.to_le_bytes());
        out.extend(part(0x0A85_91AC, e.name.as_bytes()));
        let filetime = (DATED + 11_644_473_600) * 10_000_000;
        let attr = if e.dir { 0x80 } else { 0 };
        out.extend(part(
            0x2C86_950B,
            &[&filetime.to_le_bytes()[..], &[attr]].concat(),
        ));
        if e.locked {
            out.extend(part(0x08D1_470F, &[0; 17]));
        }
        out.extend(END.to_le_bytes());
        if let Some(b) = e.block {
            out.extend(0x02B5_0C13u32.to_le_bytes());
            out.extend([b.method, 0]);
            for v in [b.size, b.packed, b.crc, END] {
                out.extend(v.to_le_bytes());
            }
            out.extend(e.data);
        }
    }
    out.extend(END.to_le_bytes());
    out
}

/// `whole` (with nothing before its entries) as a set of `n` volumes.
fn split(whole: &[u8], n: usize) -> Vec<Vec<u8>> {
    assert_eq!(whole[14..18], END.to_le_bytes());
    let body = &whole[18..];
    let size = body.len().div_ceil(n);
    let id = |i: usize| 100 + i as u32;
    body.chunks(size)
        .enumerate()
        .map(|(i, chunk)| {
            let prev = if i == 0 { 0 } else { id(i - 1) };
            let next = if i + 1 == n { 0 } else { id(i + 1) };
            let link = [prev.to_le_bytes(), next.to_le_bytes()].concat();
            [
                &head(id(i))[..],
                &part(0x24F5_A262, &link),
                &END.to_le_bytes(),
                chunk,
            ]
            .concat()
        })
        .collect()
}

fn write(t: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = t.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn out_in(t: &Path, name: &str) -> PathBuf {
    let dest = t.join(name);
    fs::create_dir(&dest).unwrap();
    dest
}

fn all(p: &Path, dest: &Path) -> OpReport {
    let mut ctl = Ctl::default();
    unpack(p, Kind::Egg, &[], dest, &mut ctl, &Limits::default())
}

const FIXTURE_TREE: [&str; 5] = [
    "empty.txt",
    "numbers.txt",
    "폴더 a/",
    "폴더 a/b.txt",
    "한글 파일.txt",
];

#[test]
fn an_egg_of_macegg_is_listed_and_unpacked() {
    let p = fixture("plain.egg");
    let idx = index_of(&p, Kind::Egg);
    assert_eq!(
        names(&idx, &[]),
        ["empty.txt", "numbers.txt", "폴더 a", "한글 파일.txt"]
    );
    assert_eq!(names(&idx, &["폴더 a"]), ["b.txt"]);
    // the folder's own entry is a folder, not a file in the way of one
    assert!(!idx.lost);
    assert!(idx.node(&[], "폴더 a").unwrap().ordinal.is_some());
    let node = idx.node(&[], "한글 파일.txt").unwrap();
    assert_eq!((node.kind, node.size), (NodeKind::File, 17));
    assert_eq!(node.mtime.map(secs), Some(DATED));
    let t = tempfile::tempdir().unwrap();
    let r = all(&p, t.path());
    assert_eq!(
        (r.outcome.clone(), r.skipped),
        (OpOutcome::Done, 0),
        "{r:?}"
    );
    assert_eq!(tree(t.path()), FIXTURE_TREE);
    let numbers: String = (1..=200).map(|n| format!("{n}\n")).collect();
    let at = |n: &str| fs::read(t.path().join(n)).unwrap();
    assert_eq!(at("numbers.txt"), numbers.as_bytes());
    assert_eq!(at("한글 파일.txt"), b"hello egg and 7z\n");
    assert_eq!(at("empty.txt"), b"");
}

#[test]
fn a_split_set_opens_from_any_of_its_volumes() {
    let t = tempfile::tempdir().unwrap();
    let whole = fs::read(fixture("plain.egg")).unwrap();
    let vols = split(&whole, 3);
    let paths: Vec<PathBuf> = (vols.iter().enumerate())
        .map(|(i, v)| write(t.path(), &format!("한 글.vol{}.egg", i + 1), v))
        .collect();
    for (i, p) in paths.iter().enumerate() {
        let dest = out_in(t.path(), &format!("out{i}"));
        let r = all(p, &dest);
        assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
        assert_eq!(tree(&dest), FIXTURE_TREE, "volume {}", i + 1);
    }
    let sum: u64 = vols.iter().map(|v| v.len() as u64).sum();
    assert_eq!(packed_len(&paths[1], Kind::Egg), Ok(sum));
}

#[test]
fn a_missing_or_foreign_volume_is_named() {
    let t = tempfile::tempdir().unwrap();
    let whole = fs::read(fixture("plain.egg")).unwrap();
    let vols = split(&whole, 3);
    let one = write(t.path(), "x.vol1.egg", &vols[0]);
    let three = write(t.path(), "x.vol3.egg", &vols[2]);
    for p in [&one, &three] {
        let e = read_index(p, Kind::Egg, false, 100).unwrap_err();
        assert!(e.contains("x.vol2.egg"), "{e}");
    }
    // a volume of another set in its place
    write(t.path(), "x.vol2.egg", &egg(&[E::stored("a", b"a")], false));
    assert!(read_index(&one, Kind::Egg, false, 100).is_err());
    fs::remove_file(&one).unwrap();
    let e = read_index(&three, Kind::Egg, false, 100).unwrap_err();
    assert!(e.contains("x.vol1.egg"), "{e}");
    // a set under a name that is not a volume's
    let odd = write(t.path(), "odd.egg", &vols[0]);
    assert!(read_index(&odd, Kind::Egg, false, 100).is_err());
}

#[cfg(unix)]
#[test]
fn a_volume_that_is_a_link_is_not_followed() {
    let t = tempfile::tempdir().unwrap();
    let vols = split(&fs::read(fixture("plain.egg")).unwrap(), 2);
    let one = write(t.path(), "x.vol1.egg", &vols[0]);
    let other = write(t.path(), "elsewhere", &vols[1]);
    std::os::unix::fs::symlink(other, t.path().join("x.vol2.egg")).unwrap();
    let e = read_index(&one, Kind::Egg, false, 100).unwrap_err();
    assert!(e.contains("x.vol2.egg"), "{e}");
}

#[test]
fn a_volume_is_never_written_over() {
    let t = tempfile::tempdir().unwrap();
    let whole = egg(
        &[E::stored("x.vol2.egg", b"bad"), E::stored("a", b"a")],
        false,
    );
    let vols = split(&whole, 2);
    let one = write(t.path(), "x.vol1.egg", &vols[0]);
    let two = write(t.path(), "x.vol2.egg", &vols[1]);
    let mut ctl = Ctl {
        answer: Some(crate::fs_ops::ConflictAction::Overwrite),
        ..Ctl::default()
    };
    let r = unpack(&one, Kind::Egg, &[], t.path(), &mut ctl, &Limits::default());
    assert_eq!(r.skipped, 1, "{r:?}");
    assert_eq!(fs::read(two).unwrap(), vols[1]);
}

#[test]
fn hostile_names_of_an_egg_are_left_out() {
    let t = tempfile::tempdir().unwrap();
    let whole = egg(
        &[
            E::stored("../up", b"1"),
            E::stored("/abs", b"2"),
            E::stored("a\\..\\..\\b", b"3"),
            E::stored("ok", b"4"),
        ],
        false,
    );
    let p = write(t.path(), "h.egg", &whole);
    let idx = index_of(&p, Kind::Egg);
    assert_eq!(
        (names(&idx, &[]), idx.unsafe_skipped),
        (vec!["ok".to_string()], 3)
    );
    let whole = egg(&[E::stored("C:\\x", b"1"), E::stored("ok", b"2")], false);
    let p = write(t.path(), "w.egg", &whole);
    let idx = read_index(&p, Kind::Egg, true, 100).unwrap();
    assert_eq!(
        (names(&idx, &[]), idx.unsafe_skipped),
        (vec!["ok".to_string()], 1)
    );
}

#[test]
fn a_broken_egg_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let whole = egg(&[E::stored("a", b"hello")], false);
    for (name, bytes) in [
        ("cut.egg", whole[..whole.len() - 7].to_vec()),
        ("short.egg", whole[..9].to_vec()),
        ("junk.egg", b"not an egg at all".to_vec()),
        ("empty.egg", Vec::new()),
    ] {
        let p = write(t.path(), name, &bytes);
        assert!(read_index(&p, Kind::Egg, false, 100).is_err(), "{name}");
    }
}

#[test]
fn claims_of_an_egg_that_do_not_hold_leave_no_file() {
    let t = tempfile::tempdir().unwrap();
    let good = E::stored("a", b"hello");
    let b = good.block.unwrap();
    let wrong_crc = E {
        block: Some(Block { crc: 1, ..b }),
        ..good.clone()
    };
    // says three bytes, the block holds five
    let too_much = E {
        size: 3,
        block: Some(Block { size: 3, ..b }),
        ..good.clone()
    };
    let sizes_differ = E {
        size: 9,
        ..good.clone()
    };
    for (name, e) in [
        ("c.egg", wrong_crc),
        ("m.egg", too_much),
        ("s.egg", sizes_differ),
    ] {
        for solid in [false, true] {
            let p = write(t.path(), name, &egg(std::slice::from_ref(&e), solid));
            let dest = out_in(t.path(), &format!("{name}{solid}"));
            let r = all(&p, &dest);
            assert!(
                matches!(r.outcome, OpOutcome::Failed(_)),
                "{name} {solid}: {r:?}"
            );
            assert!(tree(&dest).is_empty(), "{name} {solid}: {:?}", tree(&dest));
        }
    }
    // a block said to be far longer than the file
    let far = E {
        block: Some(Block {
            packed: u32::MAX,
            ..b
        }),
        ..good
    };
    let p = write(t.path(), "far.egg", &egg(&[far], false));
    assert!(read_index(&p, Kind::Egg, false, 100).is_err());
}

#[test]
fn a_locked_egg_entry_is_listed_and_refused() {
    let t = tempfile::tempdir().unwrap();
    let locked = E {
        locked: true,
        ..E::stored("s", b"secret")
    };
    let p = write(
        t.path(),
        "l.egg",
        &egg(&[locked, E::stored("a", b"a")], false),
    );
    assert!(index_of(&p, Kind::Egg).node(&[], "s").unwrap().encrypted);
    let dest = out_in(t.path(), "out");
    let r = all(&p, &dest);
    assert_eq!(
        (r.skipped, tree(&dest)),
        (1, vec!["a".to_string()]),
        "{r:?}"
    );
    assert!(r.warnings[0].contains(&encrypted_msg()));
    let e = extract_head(&p, Kind::Egg, 0, 10, &t.path().join("o")).unwrap_err();
    assert_eq!(e, encrypted_msg());
}

#[test]
fn an_unknown_method_is_named() {
    let t = tempfile::tempdir().unwrap();
    let good = E::stored("a", b"hello");
    let odd = E {
        block: Some(Block {
            method: 9,
            ..good.block.unwrap()
        }),
        ..good
    };
    let p = write(t.path(), "u.egg", &egg(&[odd, E::stored("b", b"b")], false));
    let dest = out_in(t.path(), "out");
    let r = all(&p, &dest);
    assert_eq!(tree(&dest), ["b"], "{r:?}");
    assert!(r.warnings[0].contains('9'), "{:?}", r.warnings);
}

#[test]
fn a_solid_egg_gives_the_wanted_files_in_one_pass() {
    let t = tempfile::tempdir().unwrap();
    let big = vec![b'x'; 200_000];
    let whole = egg(
        &[
            E::stored("a", &big),
            E::folder("d"),
            E::stored("d/b", b"two"),
            E::stored("none", b""),
            E::stored("c", &big),
            E::stored("e", b"five"),
        ],
        true,
    );
    let p = write(t.path(), "s.egg", &whole);
    let dest = out_in(t.path(), "out");
    let mut ctl = Ctl::default();
    let r = unpack(
        &p,
        Kind::Egg,
        &["d", "none", "e"],
        &dest,
        &mut ctl,
        &Limits::default(),
    );
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert_eq!(tree(&dest), ["d/", "d/b", "e", "none"]);
    assert_eq!(fs::read(dest.join("e")).unwrap(), b"five");
    assert_eq!(ctl.bytes, 7);
    let out = t.path().join("o");
    let idx = index_of(&p, Kind::Egg);
    let e = idx.node(&[], "e").unwrap().ordinal.unwrap();
    extract_head(&p, Kind::Egg, e, 3, &out).unwrap();
    assert_eq!(fs::read(&out).unwrap(), b"fiv");
    let stop = AtomicBool::new(true);
    let e = extract_head_cancellable(&p, Kind::Egg, e, 3, &out, &stop).unwrap_err();
    assert!(e.contains(&cancelled_msg()), "{e}");
    let mut ctl = Ctl {
        cancel: true,
        ..Ctl::default()
    };
    let dest = out_in(t.path(), "stopped");
    let r = unpack(&p, Kind::Egg, &[], &dest, &mut ctl, &Limits::default());
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
}

/// A checksum over several files is only known at its end: none of them is
/// put at its name before.
#[test]
fn a_bad_checksum_over_several_files_of_a_solid_egg_leaves_none() {
    let t = tempfile::tempdir().unwrap();
    let b = E::stored("b", b"two");
    let mut one = E::stored("a", b"one");
    one.block = None;
    let mut two = b.clone();
    two.data = b"onetwo";
    two.block = Some(Block {
        method: 0,
        size: 6,
        packed: 6,
        crc: 1,
    });
    let p = write(t.path(), "s.egg", &egg(&[one.clone(), two.clone()], true));
    let dest = out_in(t.path(), "bad");
    let r = all(&p, &dest);
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert!(tree(&dest).is_empty(), "{:?}", tree(&dest));
    two.block = Some(Block {
        crc: crc(b"onetwo"),
        ..two.block.unwrap()
    });
    let p = write(t.path(), "g.egg", &egg(&[one, two], true));
    let dest = out_in(t.path(), "good");
    let r = all(&p, &dest);
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
    assert_eq!(fs::read(dest.join("b")).unwrap(), b"two");
}

#[test]
fn a_quick_look_at_an_egg_refuses_too_many_entries_and_stops() {
    let p = fixture("plain.egg");
    assert!(read_index_until(&p, Kind::Egg, false, 2, &|| false).is_err());
    assert!(read_index_until(&p, Kind::Egg, false, 90, &|| true).is_err());
    assert!(read_index_until(&p, Kind::Egg, false, 90, &|| false).is_ok());
}

/// macegg marks a folder as Windows does (0x10) and ends its name in `\`.
#[test]
fn a_folder_marked_the_windows_way_is_a_folder() {
    let t = tempfile::tempdir().unwrap();
    let whole = egg(&[E::stored("빈\\", b""), E::stored("a", b"a")], false);
    let p = write(t.path(), "f.egg", &whole);
    let idx = index_of(&p, Kind::Egg);
    assert_eq!(idx.node(&[], "빈").unwrap().kind, NodeKind::Dir);
    let dest = out_in(t.path(), "out");
    let r = all(&p, &dest);
    assert_eq!(tree(&dest), ["a", "빈/"], "{r:?}");
}

/// The headers of a whole archive are counted together: many small ones with
/// seeks between them are given up, and the data is not counted once open.
#[test]
fn many_small_headers_with_seeks_between_are_given_up() {
    let mut r = egg::Counted::new(Cursor::new(vec![7u8; 100]), 20, 9);
    let mut buf = [0u8; 8];
    for at in [0, 30] {
        r.seek(SeekFrom::Start(at)).unwrap();
        r.read_exact(&mut buf).unwrap();
    }
    r.seek(SeekFrom::Start(60)).unwrap();
    assert!(r.read_exact(&mut buf).is_err());
    r.opened();
    r.read_exact(&mut buf).unwrap();
}

/// Too many entries are given up at the first one too many, not after the
/// whole list has been built.
#[test]
fn too_many_entries_are_given_up_while_the_list_is_read() {
    let t = tempfile::tempdir().unwrap();
    let whole = egg(&[E::folder("a"), E::folder("b"), E::folder("c")], false);
    // cut after the third one's start: reading on would find it broken
    let third = whole
        .windows(4)
        .enumerate()
        .filter(|w| w.1 == 0x0A85_90E3u32.to_le_bytes())
        .nth(2)
        .unwrap()
        .0;
    let p = write(t.path(), "m.egg", &whole[..third + 6]);
    let e = read_index_until(&p, Kind::Egg, false, 2, &|| false).unwrap_err();
    assert!(e.contains(&too_many_msg()), "{e}");
}

/// A cancel that comes while the files are being listed, seen by nothing but
/// the flag (as during the long read of a solid stream).
struct Late {
    ctl: Ctl,
    flag: Arc<AtomicBool>,
}

impl OpControl for Late {
    fn on_line(&mut self, _: Mark, _: &Path) {
        self.flag.store(true, Ordering::Relaxed);
    }
    fn on_progress(&mut self, d: u64, p: &Path) {
        self.ctl.on_progress(d, p);
    }
    fn is_cancelled(&self) -> bool {
        false
    }
    fn stop_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.flag))
    }
    fn on_conflict(&mut self, d: &Path) -> ConflictAction {
        self.ctl.on_conflict(d)
    }
}

#[test]
fn a_cancel_during_the_read_of_a_solid_egg_leaves_no_file() {
    let t = tempfile::tempdir().unwrap();
    for solid in [true, false] {
        let data = vec![b'x'; 100_000];
        let p = write(
            t.path(),
            &format!("{solid}.egg"),
            &egg(&[E::stored("a", &data), E::stored("b", &data)], solid),
        );
        let dest = out_in(t.path(), &format!("{solid}"));
        let idx = index_of(&p, Kind::Egg);
        let picked = ["a".to_string(), "b".to_string()];
        let mut plan = crate::archive::plan_extract(&idx, &[], &picked, cfg!(windows));
        // one that is not there: its line is where the cancel comes
        plan.items[0].ordinal = Some(99);
        let mut ctl = Late {
            ctl: Ctl::default(),
            flag: Arc::default(),
        };
        let r = extract(
            &p,
            Kind::Egg,
            &plan,
            &dest,
            false,
            &mut ctl,
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Cancelled, "solid {solid}: {r:?}");
        assert!(tree(&dest).is_empty(), "solid {solid}: {:?}", tree(&dest));
    }
}

#[test]
fn the_memory_of_an_lzma_block_counts_its_window() {
    use unegg::CompressionMethod::{Deflate, Lzma};
    const M: u32 = 1 << 20;
    let limit = u64::from(512 * M);
    let over = |solid, blocks: &[(unegg::CompressionMethod, u32, u32)]| {
        egg::over_memory(solid, limit, blocks.iter().copied())
    };
    assert!(over(false, &[(Lzma, 300 * M, 400 * M)]));
    assert!(!over(false, &[(Lzma, 300 * M, 100 * M)]));
    assert!(!over(false, &[(Lzma, 200 * M, 900 * M)]));
    assert!(!over(false, &[(Deflate, 900 * M, 900 * M)]));
    // the whole packed stream of a solid one, and the window once
    assert!(!over(true, &[(Lzma, 100 * M, 900 * M); 2]));
    assert!(over(true, &[(Lzma, 100 * M, 900 * M); 3]));
    assert!(!over(true, &[(Deflate, 200 * M, 900 * M); 2]));
    assert!(over(true, &[(Deflate, 200 * M, 900 * M); 3]));
}

#[test]
fn more_volumes_than_a_set_may_have_are_said_to_be_too_many() {
    let t = tempfile::tempdir().unwrap();
    let data = vec![b'v'; 100_000];
    let whole = egg(&[E::stored("a", &data)], false);
    let parts = split(&whole, 1001);
    assert_eq!(parts.len(), 1001);
    for (i, part) in parts.iter().enumerate() {
        write(t.path(), &format!("s.vol{}.egg", i + 1), part);
    }
    let e = read_index(&t.path().join("s.vol1.egg"), Kind::Egg, false, 10).unwrap_err();
    assert!(e.contains("1000"), "{e}");
}
