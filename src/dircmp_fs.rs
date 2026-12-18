//! The thin file system layer of the folder compare: list a folder tree as
//! [`Entry`] values and compare the bytes of two files, then hand both to
//! [`crate::dircmp::compare`]. Runs on a worker; every loop checks `cancel`.
//!
//! The walk is the one of the file search: links are listed by their target
//! and never followed, folders on another device are listed but not entered,
//! and only regular files are ever opened (a FIFO or a device is left out).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::dircmp::{self, Entry, Kind, NameRule, Opts, Row};

/// What the user chose besides the folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub subdirs: bool,
    pub content: bool,
    pub hidden: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            subdirs: true,
            content: false,
            hidden: false,
        }
    }
}

/// A listed tree.
#[derive(Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Folders and entries that could not be read, and special files left out.
    pub skipped: usize,
    /// Files whose bytes are not on this machine (never opened).
    pub offline: HashSet<PathBuf>,
}

/// List `root` below. `None` when cancelled. `seen` counts the entries listed
/// (for a progress text).
pub fn list_tree(
    root: &Path,
    opts: Options,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Option<Listing> {
    let mut out = Listing::default();
    let root_dev = crate::search::device_of(root);
    // folders still to read: where they are, and their path below the root
    let mut todo: Vec<(PathBuf, PathBuf)> = vec![(root.to_path_buf(), PathBuf::new())];
    while let Some((dir, rel)) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            out.skipped += 1;
            continue;
        };
        for e in rd {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Ok(e) = e else {
                out.skipped += 1;
                continue;
            };
            let name = e.file_name();
            if !opts.hidden && crate::search::is_hidden(&e, &name.to_string_lossy()) {
                continue;
            }
            let Ok(ft) = e.file_type() else {
                out.skipped += 1;
                continue;
            };
            let path = e.path();
            let entry_rel = rel.join(&name);
            let meta = e.metadata().ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let (kind, size) = if ft.is_symlink() {
                match std::fs::read_link(&path) {
                    Ok(target) => (Kind::Link(target.into_os_string()), 0),
                    Err(_) => {
                        out.skipped += 1;
                        continue;
                    }
                }
            } else if ft.is_dir() {
                (Kind::Dir, 0)
            } else if ft.is_file() {
                if crate::search::offline_entry(&e) {
                    out.offline.insert(entry_rel.clone());
                }
                (Kind::File, meta.as_ref().map_or(0, |m| m.len()))
            } else {
                // a FIFO, a socket, a device: never opened, not compared
                out.skipped += 1;
                continue;
            };
            seen.fetch_add(1, Ordering::Relaxed);
            if kind == Kind::Dir && opts.subdirs {
                if root_dev.is_none() || crate::search::device_of(&path) == root_dev {
                    todo.push((path, entry_rel.clone()));
                } else {
                    // another filesystem (a mount, a share): listed, not entered
                    out.skipped += 1;
                }
            }
            out.entries.push(Entry {
                rel: entry_rel,
                kind,
                size,
                mtime,
            });
        }
    }
    Some(out)
}

/// Whether two regular files hold the same bytes; `None` when that cannot be
/// told (unreadable, not a regular file, cancelled, an offline placeholder).
pub fn same_bytes(a: &Path, b: &Path, cancel: &AtomicBool) -> Option<bool> {
    // opened once, with O_NONBLOCK, and checked on the handle: a FIFO swapped
    // in since the listing neither blocks nor is read
    let ((fa, la), (fb, lb)) = (
        crate::diff::open_regular(a).ok()?,
        crate::diff::open_regular(b).ok()?,
    );
    if la != lb {
        return Some(false);
    }
    match crate::diff::compare_bytes(fa, fb, cancel).ok()?? {
        crate::diff::ByteCmp::Same => Some(true),
        crate::diff::ByteCmp::DiffersAt(_) => Some(false),
        crate::diff::ByteCmp::Unknown => None,
    }
}

/// What the worker returns.
#[derive(Debug)]
pub struct Outcome {
    pub rows: Vec<Row>,
    pub skipped: usize,
}

/// Compare the two folders. `None` when cancelled.
pub fn run(
    left: &Path,
    right: &Path,
    opts: Options,
    rule: NameRule,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Option<Outcome> {
    let l = list_tree(left, opts, cancel, seen)?;
    let r = list_tree(right, opts, cancel, seen)?;
    let cmp_opts = Opts {
        rule,
        subdirs: opts.subdirs,
        content: opts.content,
        tolerance: dircmp::TOLERANCE,
    };
    let rows = dircmp::compare(&l.entries, &r.entries, &cmp_opts, &mut |a, b| {
        // after a cancel the pairs still to do are not even opened
        if cancel.load(Ordering::Relaxed)
            || l.offline.contains(&a.rel)
            || r.offline.contains(&b.rel)
        {
            return None;
        }
        same_bytes(&left.join(&a.rel), &right.join(&b.rel), cancel)
    });
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    Some(Outcome {
        rows,
        skipped: l.skipped + r.skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    fn no() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn list(root: &Path, opts: Options) -> Listing {
        list_tree(root, opts, &no(), &AtomicUsize::new(0)).unwrap()
    }

    fn rels(l: &Listing) -> Vec<String> {
        let mut v: Vec<String> = l
            .entries
            .iter()
            .map(|e| e.rel.to_string_lossy().replace('\\', "/"))
            .collect();
        v.sort();
        v
    }

    fn set_mtime(p: &Path, secs: u64) {
        let f = fs::File::options().write(true).open(p).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn it_lists_files_folders_sizes_and_times_below_the_root() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("sub/deep")).unwrap();
        fs::write(t.path().join("a b.txt"), "12345").unwrap();
        fs::write(t.path().join("sub/한글 파일.txt"), "x").unwrap();
        set_mtime(&t.path().join("a b.txt"), 1_000_000);
        let l = list(t.path(), Options::default());
        assert_eq!(
            rels(&l),
            ["a b.txt", "sub", "sub/deep", "sub/한글 파일.txt"]
        );
        let a = l
            .entries
            .iter()
            .find(|e| e.rel == Path::new("a b.txt"))
            .unwrap();
        assert_eq!((a.kind.clone(), a.size), (Kind::File, 5));
        assert_eq!(a.mtime, Some(UNIX_EPOCH + Duration::from_secs(1_000_000)));
        assert_eq!(l.skipped, 0);
    }

    #[test]
    fn hidden_entries_follow_the_option_and_a_hidden_folder_is_not_entered() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".git")).unwrap();
        fs::write(t.path().join(".git/config"), "x").unwrap();
        fs::write(t.path().join(".hidden"), "x").unwrap();
        fs::write(t.path().join("shown"), "x").unwrap();
        let off = list(t.path(), Options::default());
        assert_eq!(rels(&off), ["shown"]);
        let on = list(
            t.path(),
            Options {
                hidden: true,
                ..Options::default()
            },
        );
        assert_eq!(rels(&on), [".git", ".git/config", ".hidden", "shown"]);
    }

    #[test]
    fn without_subfolders_it_lists_the_top_level_only() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("d/x"), "x").unwrap();
        fs::write(t.path().join("top"), "x").unwrap();
        let l = list(
            t.path(),
            Options {
                subdirs: false,
                ..Options::default()
            },
        );
        assert_eq!(rels(&l), ["d", "top"]);
    }

    #[test]
    fn a_cancelled_walk_returns_nothing_and_counts_what_it_saw() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let stop = AtomicBool::new(true);
        assert!(list_tree(t.path(), Options::default(), &stop, &AtomicUsize::new(0)).is_none());
        let seen = AtomicUsize::new(0);
        list_tree(t.path(), Options::default(), &no(), &seen).unwrap();
        assert_eq!(seen.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_missing_root_is_skipped_not_a_panic() {
        let t = tempfile::tempdir().unwrap();
        let l = list(&t.path().join("nope"), Options::default());
        assert!(l.entries.is_empty());
        assert_eq!(l.skipped, 1);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_listed_by_their_target_and_never_followed() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        fs::write(t.path().join("real/inner"), "x").unwrap();
        symlink("real", t.path().join("dirlink")).unwrap();
        symlink("real/inner", t.path().join("filelink")).unwrap();
        symlink("missing", t.path().join("dangling")).unwrap();
        symlink("..", t.path().join("real/loop")).unwrap();
        let l = list(t.path(), Options::default());
        assert_eq!(
            rels(&l),
            [
                "dangling",
                "dirlink",
                "filelink",
                "real",
                "real/inner",
                "real/loop"
            ]
        );
        let target = |n: &str| {
            l.entries
                .iter()
                .find(|e| e.rel == Path::new(n))
                .map(|e| e.kind.clone())
        };
        assert_eq!(target("dirlink"), Some(Kind::Link("real".into())));
        assert_eq!(target("filelink"), Some(Kind::Link("real/inner".into())));
        assert_eq!(target("dangling"), Some(Kind::Link("missing".into())));
        assert_eq!(target("real"), Some(Kind::Dir));
    }

    /// Run `f` on a thread; fail instead of hanging when it blocks.
    #[cfg(unix)]
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("blocked on a FIFO")
    }

    #[cfg(unix)]
    fn mkfifo(p: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_left_out_counted_and_never_opened() {
        let t = tempfile::tempdir().unwrap();
        mkfifo(&t.path().join("pipe"));
        fs::write(t.path().join("file"), "x").unwrap();
        let root = t.path().to_path_buf();
        let l = within(move || list(&root, Options::default()));
        assert_eq!(rels(&l), ["file"]);
        assert_eq!(l.skipped, 1);
        // comparing the bytes of a FIFO does not block either
        let (a, b) = (t.path().join("pipe"), t.path().join("file"));
        let r = within(move || same_bytes(&a, &b, &AtomicBool::new(false)));
        assert_eq!(r, None);
    }

    #[test]
    fn same_bytes_tells_equal_different_and_unreadable() {
        let t = tempfile::tempdir().unwrap();
        let p = |n: &str| t.path().join(n);
        fs::write(p("a"), "hello world").unwrap();
        fs::write(p("b"), "hello world").unwrap();
        fs::write(p("c"), "hello_world").unwrap();
        fs::write(p("d"), "hello").unwrap();
        fs::create_dir(p("dir")).unwrap();
        assert_eq!(same_bytes(&p("a"), &p("b"), &no()), Some(true));
        assert_eq!(same_bytes(&p("a"), &p("c"), &no()), Some(false));
        assert_eq!(same_bytes(&p("a"), &p("d"), &no()), Some(false));
        assert_eq!(same_bytes(&p("a"), &p("gone"), &no()), None);
        assert_eq!(same_bytes(&p("a"), &p("dir"), &no()), None);
        let stop = AtomicBool::new(true);
        assert_eq!(same_bytes(&p("a"), &p("b"), &stop), None, "cancelled");
    }

    fn pair() -> (tempfile::TempDir, tempfile::TempDir) {
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
    }

    fn go(l: &Path, r: &Path, opts: Options) -> Outcome {
        run(
            l,
            r,
            opts,
            NameRule::platform(),
            &no(),
            &AtomicUsize::new(0),
        )
        .unwrap()
    }

    #[test]
    fn run_compares_two_real_folders() {
        use crate::dircmp::State;
        let (l, r) = pair();
        for (root, only) in [(l.path(), "only-left.txt"), (r.path(), "only-right.txt")] {
            fs::create_dir(root.join("sub")).unwrap();
            fs::write(root.join(only), "x").unwrap();
            fs::write(root.join("sub/same.txt"), "same").unwrap();
            set_mtime(&root.join("sub/same.txt"), 5_000_000);
            fs::write(root.join("한글 it's.txt"), "v1").unwrap();
        }
        set_mtime(&l.path().join("한글 it's.txt"), 5_000_100);
        set_mtime(&r.path().join("한글 it's.txt"), 5_000_000);
        fs::create_dir(l.path().join("newdir")).unwrap();
        fs::write(l.path().join("newdir/f"), "12345").unwrap();
        let out = go(l.path(), r.path(), Options::default());
        let got: Vec<(String, State)> = out
            .rows
            .iter()
            .map(|r| (r.rel().to_string_lossy().replace('\\', "/"), r.state))
            .collect();
        assert_eq!(
            got,
            [
                ("newdir".into(), State::OnlyLeft),
                ("only-left.txt".into(), State::OnlyLeft),
                ("only-right.txt".into(), State::OnlyRight),
                ("sub/same.txt".into(), State::Same),
                ("한글 it's.txt".into(), State::LeftNewer),
            ]
        );
        let nd = &out.rows[0];
        assert_eq!(nd.left.as_ref().unwrap().size, 5, "folder total");
    }

    #[test]
    fn content_mode_catches_same_size_same_time_files_that_differ() {
        use crate::dircmp::State;
        let (l, r) = pair();
        fs::write(l.path().join("f"), "aaaa").unwrap();
        fs::write(r.path().join("f"), "aaab").unwrap();
        set_mtime(&l.path().join("f"), 7_000_000);
        set_mtime(&r.path().join("f"), 7_000_000);
        let plain = go(l.path(), r.path(), Options::default());
        assert_eq!(plain.rows[0].state, State::Same, "size + time say same");
        let deep = go(
            l.path(),
            r.path(),
            Options {
                content: true,
                ..Options::default()
            },
        );
        assert_eq!(deep.rows[0].state, State::Differs);
        // equal bytes with other times are the same
        fs::write(r.path().join("f"), "aaaa").unwrap();
        set_mtime(&r.path().join("f"), 7_000_500);
        let deep = go(
            l.path(),
            r.path(),
            Options {
                content: true,
                ..Options::default()
            },
        );
        assert_eq!(deep.rows[0].state, State::Same);
    }

    #[test]
    fn a_cancelled_run_returns_none() {
        let (l, r) = pair();
        fs::write(l.path().join("f"), "x").unwrap();
        let stop = AtomicBool::new(true);
        let out = run(
            l.path(),
            r.path(),
            Options::default(),
            NameRule::EXACT,
            &stop,
            &AtomicUsize::new(0),
        );
        assert!(out.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn names_with_quotes_and_newlines_come_through() {
        let (l, r) = pair();
        for n in ["it's \"q\".txt", "two\nlines", "a b"] {
            fs::write(l.path().join(n), "x").unwrap();
        }
        let out = go(l.path(), r.path(), Options::default());
        let mut names: Vec<String> = out
            .rows
            .iter()
            .map(|r| r.rel().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["a b", "it's \"q\".txt", "two\nlines"]);
    }
}
