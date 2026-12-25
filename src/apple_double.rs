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
    (!x.is_empty()).then_some(OsStr::new(x))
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
    let mut after: HashMap<&OsStr, &OsString> = HashMap::new();
    for n in &names {
        let Some(x) = owner(n).filter(|x| there.contains(x)) else {
            continue;
        };
        let Some(l) = look(n).filter(|l| l.regular && l.refused) else {
            continue;
        };
        left_out.insert(n.as_os_str());
        if !l.magic {
            after.insert(x, n);
        }
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names.iter().filter(|n| !left_out.contains(n.as_os_str())) {
        let mut next = Some(n);
        while let Some(n) = next {
            out.push(n.clone());
            next = after.get(n.as_os_str()).copied();
        }
    }
    out
}

/// [`arrange`] for the names of the folder `dir`.
pub fn arrange_in(dir: &Path, names: Vec<OsString>) -> Vec<OsString> {
    arrange(names, &|n| look(&crate::platform::join_exact(dir, n)))
}

/// Put `._X` before `X` where `first` says so: for a folder merged into one
/// that is there, whose removal at the end would take `._X` with it.
pub fn lead(names: &mut Vec<OsString>, first: &dyn Fn(&OsStr) -> bool) {
    let mut i = 0;
    while i < names.len() {
        if let Some(x) = owner(&names[i])
            && let Some(at) = names[..i].iter().position(|n| n == x)
            && first(x)
        {
            let n = names.remove(i);
            names.insert(at, n);
        }
        i += 1;
    }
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
    // one that cannot be read is not known to be the user's: an ordinary file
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
