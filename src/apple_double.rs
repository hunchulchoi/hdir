//! `._name` files on a macOS drive without extended attributes of its own
//! (exFAT), HDIR-384.
//!
//! There macOS keeps the attributes of `name` in a file `._name` beside it,
//! the *companion*: it shows in listings, refuses its own attributes, and goes
//! wherever `name` goes. Copying `name` with its attributes carries it, so it
//! is no entry of its own. A file of the user's by such a name is one, and it
//! is *paired*: deleting or renaming `name` takes it along all the same.

use crate::platform::MetaCopy;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

/// What the start of every companion is.
pub const MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

/// What a look at a `._` entry found.
#[derive(Debug, Clone, Copy, Default)]
pub struct Look {
    pub regular: bool,
    /// Its own attributes are refused (`EPERM`).
    pub refused: bool,
    /// It begins with [`MAGIC`].
    pub magic: bool,
}

/// The name `._X` would be beside.
fn owner(name: &OsStr) -> Option<&OsStr> {
    let x = name.to_str()?.strip_prefix("._")?;
    // (`._.` is no companion of the folder itself)
    (!matches!(x, "" | "." | "..")).then_some(OsStr::new(x))
}

/// `._name` beside `path`.
fn beside(path: &Path) -> Option<PathBuf> {
    let mut name = OsString::from("._");
    name.push(path.file_name()?);
    Some(path.with_file_name(name))
}

/// Whether `next` is the `._` file of `of`.
pub fn is_beside(next: &Path, of: &Path) -> bool {
    beside(of).as_deref() == Some(next)
}

/// The names of one folder as they are to be handled: companions are left
/// out, and a paired file comes right after the entry it is beside (renaming
/// that one to a place takes what is at `._name` there away). `look` is
/// asked about `._` names only.
pub fn arrange(names: Vec<OsString>, look: &dyn Fn(&OsStr) -> Option<Look>) -> Vec<OsString> {
    if !names.iter().any(|n| owner(n).is_some()) {
        return names;
    }
    let there: HashSet<&OsStr> = names.iter().map(OsString::as_os_str).collect();
    let mut left_out = HashSet::new();
    // by the name it is beside: a `._` file, and whether it is a companion
    let mut after: HashMap<&OsStr, (&OsString, bool)> = HashMap::new();
    for n in &names {
        let Some(x) = owner(n).filter(|x| there.contains(x)) else {
            continue;
        };
        let Some(l) = look(n).filter(|l| l.regular && l.refused) else {
            continue;
        };
        left_out.insert(n.as_os_str());
        after.insert(x, (n, l.magic));
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names.iter().filter(|n| !left_out.contains(n.as_os_str())) {
        out.push(n.clone());
        // what is beside a companion is the user's all the same
        let mut last = n;
        while let Some(&(next, companion)) = after.get(last.as_os_str()) {
            if !companion {
                out.push(next.clone());
            }
            last = next;
        }
    }
    out
}

/// [`arrange`] for the names of the folder `dir`.
pub fn arrange_in(dir: &Path, names: Vec<OsString>) -> Vec<OsString> {
    arrange(names, &|n| look(&crate::platform::join_exact(dir, n)))
}

/// The entry whose companion `path` is: what [`arrange`] leaves out, for a walk
/// that takes one entry at a time. Only `._` names are looked at.
pub fn companion_of(path: &Path) -> Option<PathBuf> {
    let x = path.with_file_name(path.file_name().and_then(owner)?);
    (look(path).is_some_and(|l| l.regular && l.refused && l.magic)
        && std::fs::symlink_metadata(&x).is_ok())
    .then_some(x)
}

/// [`companion_of`], where only the answer counts.
pub fn is_companion(path: &Path) -> bool {
    companion_of(path).is_some()
}

/// Refuses what would replace the paired `._` file of `to`: on such a drive a
/// new entry `to`, or one renamed to it, brings its own companion.
pub fn spare(to: &Path) -> io::Result<()> {
    let Some(own) = partner(to) else {
        return Ok(());
    };
    let own = crate::platform::shown(Path::new(own.file_name().unwrap_or_default()));
    Err(io::Error::other(crate::tr!(
        "옆에 있는 {own} 파일이 지워지게 되어 하지 않음. 그 파일의 이름을 먼저 바꾸세요",
        "not done, it would delete your own file {own} beside it; rename that one first"
    )))
}

/// [`spare`] for a new `to`: one that is there is left to the caller to refuse.
pub fn spare_new(to: &Path) -> io::Result<()> {
    match spare(to) {
        Err(_) if std::fs::symlink_metadata(to).is_ok() => Ok(()),
        done => done,
    }
}

/// `names` with `._X` before `X` where `first` says so: for a folder merged into
/// one that is there, whose removal at the end would take `._X` with it.
pub fn lead(names: Vec<OsString>, first: &dyn Fn(&OsStr) -> bool) -> Vec<OsString> {
    let there: HashSet<&OsStr> = names.iter().map(OsString::as_os_str).collect();
    let early: HashMap<&OsStr, &OsString> = (names.iter())
        .filter_map(|n| Some((owner(n)?, n)))
        .filter(|(x, _)| there.contains(x) && first(x))
        .collect();
    let mut out = Vec::with_capacity(names.len());
    for n in &names {
        if let Some(own) = early.get(n.as_os_str()) {
            out.push((*own).clone());
        }
        if !owner(n).is_some_and(|x| early.contains_key(x)) {
            out.push(n.clone());
        }
    }
    out
}

/// The order to handle `sources` in: a `._X` chosen together with its `X`
/// right after it, so nothing is deleted between the two.
pub fn pairs_together(sources: &[PathBuf]) -> Vec<usize> {
    let at: HashMap<&Path, usize> = (sources.iter().enumerate())
        .map(|(i, p)| (p.as_path(), i))
        .collect();
    let follows: HashMap<usize, usize> = (sources.iter().enumerate())
        .filter_map(|(i, p)| Some((i, *at.get(beside(p)?.as_path())?)))
        .collect();
    let late: HashSet<usize> = follows.values().copied().collect();
    let mut out = Vec::with_capacity(sources.len());
    for i in (0..sources.len()).filter(|i| !late.contains(i)) {
        let mut next = Some(i);
        while let Some(i) = next {
            out.push(i);
            next = follows.get(&i).copied();
        }
    }
    out
}

/// The paired `._` file of `path`: the user's own, which deleting `path`
/// would take along.
pub fn partner(path: &Path) -> Option<PathBuf> {
    let p = beside(path)?;
    look(&p)
        .is_some_and(|l| l.regular && l.refused && !l.magic)
        .then_some(p)
}

/// Whether `lost`, from reading the attributes of `src` on macOS, is only that
/// there are none: a `._` file there refuses them (`EPERM`), and a file beside
/// a `._` file of the user's answers "no such attribute" (`ENOATTR`).
pub fn nothing_to_lose(mac: bool, src: &Path, lost: &MetaCopy, paired: bool) -> bool {
    const EPERM: i32 = 1;
    const ENOATTR: i32 = 93;
    let dot = src.file_name().and_then(owner).is_some();
    mac && lost.lost == ["?"]
        && match lost.err.as_ref().and_then(std::io::Error::raw_os_error) {
            Some(EPERM) => dot,
            Some(ENOATTR) => paired,
            _ => false,
        }
}

/// Whether the error `e`, from listing the attributes of `src`, only says that
/// it has none. A move goes by it before it deletes its source, so only what
/// was measured counts: on exFAT and FAT, a `._` file and a file beside a `._`
/// file of the user's. Elsewhere a refusal may hide attributes.
pub fn has_none(src: &Path, e: &io::Error) -> bool {
    crate::platform::on_fat(src) && none_there(src, e.raw_os_error())
}

/// [`has_none`] on such a drive.
fn none_there(src: &Path, errno: Option<i32>) -> bool {
    const EPERM: i32 = 1;
    const ENOATTR: i32 = 93;
    match errno {
        // (a folder of such a name lists its attributes like any other)
        Some(EPERM) => {
            let dot = src.file_name().and_then(owner).is_some();
            dot && look(src).is_some_and(|l| l.regular && l.refused)
        }
        Some(ENOATTR) => partner(src).is_some(),
        _ => false,
    }
}

/// Clear what is no loss ([`nothing_to_lose`]).
pub fn forgive(src: &Path, meta: &mut MetaCopy) {
    let mac = cfg!(target_os = "macos");
    if !meta.lost.is_empty() && nothing_to_lose(mac, src, meta, mac && partner(src).is_some()) {
        *meta = MetaCopy::default();
    }
}

/// What the `._` entry `path` is; `None` off macOS, or when it is not there.
fn look(path: &Path) -> Option<Look> {
    #[cfg(test)]
    if let Some(fake) = FAKE.with(std::cell::Cell::get) {
        return fake(path);
    }
    look_here(path)
}

#[cfg(target_os = "macos")]
fn look_here(path: &Path) -> Option<Look> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let regular = std::fs::symlink_metadata(path).ok()?.is_file();
    let refused = regular && crate::platform::xattrs_refused(path);
    let mut head = [0; 4];
    let magic = refused
        && std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok()
        && head == MAGIC;
    // one that cannot be read, or is shorter, is taken for the user's
    Some(Look {
        regular,
        refused,
        magic,
    })
}

#[cfg(not(target_os = "macos"))]
fn look_here(_: &Path) -> Option<Look> {
    None
}

#[cfg(test)]
type Fake = fn(&Path) -> Option<Look>;

#[cfg(test)]
thread_local! {
    static FAKE: std::cell::Cell<Option<Fake>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with `fake` in place of the look, on this thread.
#[cfg(test)]
pub fn with_look<T>(fake: Fake, f: impl FnOnce() -> T) -> T {
    let was = FAKE.with(|c| c.replace(Some(fake)));
    let out = f();
    FAKE.with(|c| c.set(was));
    out
}

/// A drive such as exFAT for [`with_look`]: every `._` file there is refuses
/// its attributes, and one that begins with [`MAGIC`] is a companion.
#[cfg(test)]
pub fn exfat_look(path: &Path) -> Option<Look> {
    let m = std::fs::symlink_metadata(path).ok()?;
    Some(Look {
        regular: m.is_file(),
        refused: true,
        magic: std::fs::read(path).is_ok_and(|b| b.starts_with(&MAGIC)),
    })
}

/// What [`exfat_look`] takes for a companion.
#[cfg(test)]
pub fn write_companion(path: PathBuf) {
    std::fs::write(path, [&MAGIC[..], b"attrs"].concat()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPANION: Look = Look {
        regular: true,
        refused: true,
        magic: true,
    };
    const TEXT: Look = Look {
        magic: false,
        ..COMPANION
    };

    fn arranged(names: &[&str], look: Look) -> Vec<String> {
        let names = names.iter().map(OsString::from).collect();
        arrange(names, &|_| Some(look))
            .into_iter()
            .map(|n| n.into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_move_takes_only_a_known_refusal_for_no_attributes() {
        const EPERM: i32 = 1;
        const EACCES: i32 = 13;
        const ENOATTR: i32 = 93;
        let t = tempfile::tempdir().unwrap();
        for n in ["x", "._x", "mine", "._mine"] {
            std::fs::write(t.path().join(n), "text").unwrap();
        }
        std::fs::create_dir(t.path().join("._dir")).unwrap();
        let cases = [
            ("._x", EPERM, true),
            ("._mine", EPERM, true),
            ("mine", ENOATTR, true),
            // not a file, not a `._` name, not beside the user's, not known
            ("._dir", EPERM, false),
            ("x", EPERM, false),
            ("x", ENOATTR, false),
            ("._x", EACCES, false),
            ("._gone", EPERM, false),
        ];
        let fake: Fake = |p| {
            let m = std::fs::symlink_metadata(p).ok()?;
            Some(Look {
                regular: m.is_file(),
                refused: true,
                magic: p.ends_with("._x"),
            })
        };
        with_look(fake, || {
            for (n, errno, none) in cases {
                let p = t.path().join(n);
                assert_eq!(none_there(&p, Some(errno)), none, "{n} {errno}");
                // the same answers from a drive that is neither exFAT nor FAT
                let e = std::io::Error::from_raw_os_error(errno);
                assert!(!has_none(&p, &e), "{n} {errno}");
            }
        });
    }

    #[test]
    fn a_companion_is_no_entry_of_its_own() {
        let names = ["._a b", "a b", "._sub", "sub", "._._x", "._x", "x"];
        assert_eq!(arranged(&names, COMPANION), ["a b", "sub", "x"]);
    }

    #[test]
    fn only_all_four_conditions_make_a_companion() {
        // an orphan, and a name that is nothing but `._`
        let names = ["._gone", "._", "other"];
        assert_eq!(arranged(&names, COMPANION), names);
        for look in [
            Look {
                regular: false,
                ..COMPANION
            },
            Look {
                refused: false,
                ..COMPANION
            },
            Look {
                refused: false,
                ..TEXT
            },
        ] {
            assert_eq!(arranged(&["._x", "x"], look), ["._x", "x"]);
        }
        let none = arrange(vec!["._x".into(), "x".into()], &|_| None);
        assert_eq!(none, ["._x", "x"]);
    }

    /// Renaming `x` to a place takes what is at `._x` there away, so the
    /// user's own `._x` goes after `x`.
    #[test]
    fn a_paired_file_comes_right_after_what_it_is_beside() {
        assert_eq!(
            arranged(&["._x", "a", "x", "z"], TEXT),
            ["a", "x", "._x", "z"]
        );
    }

    #[test]
    fn the_users_file_beside_a_companion_is_not_lost_with_it() {
        let names = ["._._x", "._x", "x"].map(OsString::from).to_vec();
        let look = |n: &OsStr| Some(if n == "._x" { COMPANION } else { TEXT });
        assert_eq!(arrange(names, &look), ["x", "._._x"]);
    }

    #[test]
    fn a_folder_that_is_merged_comes_after_its_paired_file() {
        let names = ["a", "sub", "._sub", "._x", "x", "._gone"];
        let lead = |first: &dyn Fn(&OsStr) -> bool| lead(names.map(OsString::from).to_vec(), first);
        assert_eq!(
            lead(&|n| n == "sub"),
            ["a", "._sub", "sub", "._x", "x", "._gone"]
        );
        assert_eq!(lead(&|_| false), names);
    }

    #[test]
    fn only_dot_underscore_names_are_looked_at() {
        let asked = std::cell::RefCell::new(Vec::new());
        let names = ["x", "._x", ".hidden", "._gone"].map(OsString::from);
        arrange(names.to_vec(), &|n| {
            asked.borrow_mut().push(n.to_owned());
            None
        });
        // an orphan needs no look either
        assert_eq!(*asked.borrow(), ["._x"]);
    }

    #[test]
    fn is_companion_looks_at_dot_underscore_names_only() {
        let t = tempfile::tempdir().unwrap();
        for n in ["x", ".hidden"] {
            std::fs::write(t.path().join(n), "x").unwrap();
        }
        write_companion(t.path().join("._x"));
        write_companion(t.path().join("._gone"));
        let never: Fake = |p| panic!("looked at {p:?}");
        with_look(never, || {
            for n in ["x", ".hidden", "._"] {
                assert!(!is_companion(&t.path().join(n)), "{n}");
            }
        });
        with_look(exfat_look, || {
            assert!(is_companion(&t.path().join("._x")));
            assert!(!is_companion(&t.path().join("._gone")), "an orphan");
        });
        // one that does not refuse its attributes, as on APFS
        assert!(!is_companion(&t.path().join("._x")));
    }

    /// A walk by single entries leaves out what a sorted list leaves out.
    #[test]
    fn is_companion_agrees_with_arrange() {
        let t = tempfile::tempdir().unwrap();
        let companions = [
            "._x",
            "._._x",
            "._y",
            "._.",
            "._..",
            "._gone",
            "._한글 it's",
        ];
        // (Windows has no names that end with a dot)
        for n in companions
            .iter()
            .filter(|n| cfg!(unix) || !n.ends_with('.'))
        {
            write_companion(t.path().join(n));
        }
        for n in ["x", "한글 it's", "mine", "._mine"] {
            std::fs::write(t.path().join(n), "text").unwrap();
        }
        std::fs::create_dir(t.path().join("y")).unwrap();
        std::fs::create_dir(t.path().join("z")).unwrap();
        std::fs::create_dir(t.path().join("._z")).unwrap();
        let names: Vec<OsString> = (std::fs::read_dir(t.path()).unwrap())
            .map(|e| e.unwrap().file_name())
            .collect();
        with_look(exfat_look, || {
            let mut listed = arrange_in(t.path(), names.clone());
            let mut walked = names.clone();
            walked.retain(|n| !is_companion(&t.path().join(n)));
            listed.sort();
            walked.sort();
            assert_eq!(walked, listed);
            assert_eq!(walked.len(), names.len() - 4, "{walked:?}");
        });
    }

    #[test]
    fn only_a_refusal_on_macos_about_a_dot_underscore_file_is_no_loss() {
        let lost = |errno| crate::platform::MetaCopy {
            lost: vec!["?".into()],
            acl_lost: true,
            err: Some(std::io::Error::from_raw_os_error(errno)),
        };
        let x = Path::new("/d/._x");
        assert!(nothing_to_lose(true, x, &lost(1), false));
        assert!(!nothing_to_lose(false, x, &lost(1), false));
        assert!(!nothing_to_lose(true, x, &lost(5), false));
        assert!(!nothing_to_lose(true, Path::new("/d/x"), &lost(1), false));
        let mut more = lost(1);
        more.lost.push("ACL".into());
        assert!(!nothing_to_lose(true, x, &more, false));
        // `x` beside a `._x` of the user's: "no such attribute" (ENOATTR)
        let y = Path::new("/d/x");
        assert!(nothing_to_lose(true, y, &lost(93), true));
        assert!(!nothing_to_lose(true, y, &lost(93), false));
        assert!(!nothing_to_lose(true, y, &lost(1), true));
    }
}
