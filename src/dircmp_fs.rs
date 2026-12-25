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

use crate::dircmp::{self, Blocked, Entry, Kind, NameRule, Opts, Row, State, Why};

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
    /// Folders not looked into: listing one would download it. In
    /// [`Listing::blocked`] too.
    pub away: Vec<PathBuf>,
    /// The same of hidden folders that are not shown.
    pub away_hidden: Vec<PathBuf>,
    /// Folders listed but not looked into (unreadable, another device, hidden).
    pub blocked: Vec<Blocked>,
    /// The root itself could not be read: there is nothing to compare.
    pub root_error: Option<String>,
}

/// How far the worker has got, for the status text.
#[derive(Debug, Default)]
pub struct Progress {
    /// Entries listed.
    pub seen: AtomicUsize,
    /// File pairs whose bytes are to be compared, and those done.
    pub content_total: AtomicUsize,
    pub content_done: AtomicUsize,
}

/// Asked of a file before its bytes are read: would that download it?
pub type AwayFn<'a> = &'a dyn Fn(&Path, &std::fs::Metadata) -> bool;

/// The device a folder is on; `None` when there is no such thing.
pub type DeviceFn<'a> = &'a dyn Fn(&Path) -> Option<u64>;

/// What a compare asks the computer about, replaceable by tests.
pub struct World<'a> {
    pub device: DeviceFn<'a>,
    pub away: AwayFn<'a>,
    /// Entries looked at, in the whole compare, in the hidden folders of the
    /// folders only one side has. `None`: they are not looked into (nothing marks an entry).
    pub scout: Option<usize>,
}

/// [`World::scout`] on a computer with cloud marks.
const HIDDEN_CAP: usize = 100_000;

impl World<'static> {
    pub fn real() -> Self {
        World {
            device: &crate::search::device_of,
            away: &|_, md| crate::cloud::is_not_downloaded(md),
            scout: (crate::cloud::here() != crate::cloud::Os::Linux).then_some(HIDDEN_CAP),
        }
    }
}

/// List `root` below. `None` when cancelled. `seen` counts the entries listed
/// (for a progress text).
pub fn list_tree(
    root: &Path,
    opts: Options,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Option<Listing> {
    list_tree_with(root, opts, cancel, seen, &World::real())
}

/// [`list_tree`] with the [`World`] replaceable (tests).
pub fn list_tree_with(
    root: &Path,
    opts: Options,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    world: &World,
) -> Option<Listing> {
    let World { device, away, .. } = world;
    let mut out = Listing::default();
    let root_dev = device(root);
    // folders still to read: where they are, and their path below the root
    let mut todo: Vec<(PathBuf, PathBuf)> = vec![(root.to_path_buf(), PathBuf::new())];
    while let Some((dir, rel)) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // what could not be read of a folder makes the whole folder unknown
        let mut incomplete = false;
        let give_up = |out: &mut Listing, incomplete: &mut bool| {
            out.skipped += 1;
            *incomplete = true;
        };
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if rel.as_os_str().is_empty() => {
                out.root_error = Some(format!("{}: {e}", dir.display()));
                out.skipped += 1;
                continue;
            }
            Err(_) => {
                out.skipped += 1;
                out.blocked.push(Blocked {
                    rel,
                    why: Why::Unreadable,
                });
                continue;
            }
        };
        for e in rd {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Ok(e) = e else {
                give_up(&mut out, &mut incomplete);
                continue;
            };
            let name = e.file_name();
            let Ok(ft) = e.file_type() else {
                give_up(&mut out, &mut incomplete);
                continue;
            };
            let entry_rel = rel.join(&name);
            if !opts.hidden && crate::search::is_hidden(&e, &name.to_string_lossy()) {
                if ft.is_dir() && opts.subdirs {
                    if e.metadata()
                        .is_ok_and(|m| away(&crate::platform::join_exact(&dir, &name), &m))
                    {
                        out.away_hidden.push(entry_rel.clone());
                    }
                    out.blocked.push(Blocked {
                        rel: entry_rel,
                        why: Why::Hidden,
                    });
                }
                continue;
            }
            let path = crate::platform::join_exact(&dir, &name);
            // it goes with the file it is beside, and is not to be compared
            if crate::apple_double::is_companion(&path) {
                continue;
            }
            let meta = e.metadata().ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let (kind, size) = if ft.is_symlink() {
                match std::fs::read_link(&path) {
                    Ok(target) => (Kind::Link(target.into_os_string()), 0),
                    Err(_) => {
                        give_up(&mut out, &mut incomplete);
                        continue;
                    }
                }
            } else if ft.is_dir() {
                (Kind::Dir, 0)
            } else if ft.is_file() {
                if meta.as_ref().is_some_and(|m| away(&path, m)) {
                    out.offline.insert(entry_rel.clone());
                }
                (Kind::File, meta.as_ref().map_or(0, |m| m.len()))
            } else {
                // a FIFO, a socket, a device: never opened, not compared
                out.skipped += 1;
                continue;
            };
            seen.fetch_add(1, Ordering::Relaxed);
            if kind == Kind::Dir && opts.subdirs && meta.as_ref().is_some_and(|m| away(&path, m)) {
                out.away.push(entry_rel.clone());
                out.blocked.push(Blocked {
                    rel: entry_rel.clone(),
                    why: Why::NotDownloaded,
                });
            } else if kind == Kind::Dir && opts.subdirs {
                if root_dev.is_none() || device(&path) == root_dev {
                    todo.push((path, entry_rel.clone()));
                } else {
                    // another filesystem (a mount, a share): listed, not entered
                    out.skipped += 1;
                    out.blocked.push(Blocked {
                        rel: entry_rel.clone(),
                        why: Why::OtherDevice,
                    });
                }
            }
            out.entries.push(Entry {
                rel: entry_rel,
                kind,
                size,
                mtime,
            });
        }
        if incomplete && !rel.as_os_str().is_empty() {
            out.blocked.push(Blocked {
                rel,
                why: Why::Unreadable,
            });
        }
    }
    Some(out)
}

/// What a look through a folder for what is not downloaded found.
enum Scout {
    Clear,
    Away,
    /// Not all of it could be looked at.
    Unknown,
}

/// Look through `dir` for a folder that is not downloaded, up to `left`
/// entries. Such a folder is not listed, and what is on another device is not
/// entered.
fn scout(
    dir: &Path,
    root_dev: Option<u64>,
    cancel: &AtomicBool,
    world: &World,
    left: &mut usize,
) -> Scout {
    if *left == 0 {
        return Scout::Unknown;
    }
    let mut todo = vec![dir.to_path_buf()];
    let mut all = true;
    while let Some(dir) = todo.pop() {
        if root_dev.is_some() && (world.device)(&dir) != root_dev {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            all = false;
            continue;
        };
        for e in rd {
            if cancel.load(Ordering::Relaxed) {
                return Scout::Unknown;
            }
            let found = e.and_then(|e| e.file_type().map(|ft| (e, ft)));
            let path = (found.as_ref().ok())
                .map(|(e, _)| crate::platform::join_exact(&dir, &e.file_name()));
            // a companion is no entry, and takes nothing of the budget
            if path
                .as_deref()
                .is_some_and(crate::apple_double::is_companion)
            {
                continue;
            }
            if *left == 0 {
                return Scout::Unknown;
            }
            *left -= 1;
            let (Ok((e, ft)), Some(path)) = (found, path) else {
                all = false;
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            match e.metadata() {
                Ok(m) if (world.away)(&path, &m) => return Scout::Away,
                Ok(_) => todo.push(path),
                Err(_) => all = false,
            }
        }
    }
    if all { Scout::Clear } else { Scout::Unknown }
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
    /// Pairs not compared by content, folders not looked into and hidden ones
    /// that keep a shown folder from being copied: not downloaded.
    pub not_downloaded: usize,
    /// Nothing could be compared: a root that cannot be read, or roots that
    /// are one folder.
    pub error: Option<String>,
}

impl Outcome {
    fn failed(msg: String) -> Outcome {
        Outcome {
            rows: Vec::new(),
            skipped: 0,
            not_downloaded: 0,
            error: Some(msg),
        }
    }
}

/// Compare the two folders. `None` when cancelled.
pub fn run(
    left: &Path,
    right: &Path,
    opts: Options,
    rule: NameRule,
    cancel: &AtomicBool,
    progress: &Progress,
) -> Option<Outcome> {
    run_with(left, right, opts, rule, cancel, progress, &World::real())
}

/// [`run`] with the [`World`] replaceable (tests).
pub fn run_with(
    left: &Path,
    right: &Path,
    opts: Options,
    rule: NameRule,
    cancel: &AtomicBool,
    progress: &Progress,
    world: &World,
) -> Option<Outcome> {
    let device = world.device;
    // resolved here, on the worker (it may touch a slow mount); a root that
    // cannot be resolved is refused rather than compared by its raw spelling
    let mut resolved = Vec::new();
    for p in [left, right] {
        match std::fs::canonicalize(crate::platform::exact(p)) {
            Ok(r) => resolved.push(r),
            Err(e) => {
                return Some(Outcome::failed(format!(
                    "{}: {e}",
                    crate::platform::shown(p)
                )));
            }
        }
    }
    if dircmp::overlap(&resolved[0], &resolved[1]) {
        return Some(Outcome::failed(
            crate::i18n::t(
                "같은 폴더이거나 한쪽이 다른 쪽 안에 있어 비교할 수 없음",
                "The folders are the same, or one is inside the other",
            )
            .to_string(),
        ));
    }
    let l = list_tree_with(left, opts, cancel, &progress.seen, world)?;
    let r = list_tree_with(right, opts, cancel, &progress.seen, world)?;
    if let Some(e) = l.root_error.clone().or_else(|| r.root_error.clone()) {
        return Some(Outcome::failed(e));
    }
    let cmp_opts = Opts {
        rule,
        subdirs: opts.subdirs,
        content: opts.content,
        tolerance: dircmp::TOLERANCE,
    };
    // left paths of the pairs whose bytes were left in the cloud
    let mut unread = HashSet::new();
    let mut rows = dircmp::compare_with(
        &l.entries,
        &r.entries,
        (&l.blocked, &r.blocked),
        &cmp_opts,
        &mut |a, b| {
            // after a cancel the pairs still to do are not even opened
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            // two empty files: the same, and there is nothing to fetch
            if a.size == 0 && b.size == 0 {
                progress.content_done.fetch_add(1, Ordering::Relaxed);
                return Some(true);
            }
            if l.offline.contains(&a.rel) || r.offline.contains(&b.rel) {
                unread.insert(a.rel.clone());
                return None;
            }
            let same = same_bytes(
                &crate::platform::exact(&left.join(&a.rel)),
                &crate::platform::exact(&right.join(&b.rel)),
                cancel,
            );
            progress.content_done.fetch_add(1, Ordering::Relaxed);
            same
        },
        &mut |n| progress.content_total.store(n, Ordering::Relaxed),
    );
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    // the folders that are not downloaded, and each one around them
    let around = |list: &Listing| -> HashSet<PathBuf> {
        let away = list.away.iter().chain(&list.away_hidden);
        away.flat_map(|p| p.ancestors())
            .map(Path::to_path_buf)
            .collect()
    };
    let (mut around_l, mut around_r) = (around(&l), around(&r));
    // A one-sided folder is copied with its hidden folders, which were not
    // listed: look in those for what is not downloaded.
    let mut unsure = HashSet::new();
    if let Some(cap) = world.scout {
        // one budget for the whole compare
        let mut budget = cap;
        for row in &rows {
            let (list, root, own, around) = match row.state {
                State::OnlyLeft => (&l, left, &row.left, &mut around_l),
                State::OnlyRight => (&r, right, &row.right, &mut around_r),
                _ => continue,
            };
            let Some(own) = own.as_ref().filter(|e| e.kind == Kind::Dir) else {
                continue;
            };
            if around.contains(&own.rel) {
                continue;
            }
            let hidden = list
                .blocked
                .iter()
                .filter(|b| b.why == Why::Hidden && b.rel.starts_with(&own.rel));
            for b in hidden {
                let dir = crate::platform::exact(&root.join(&b.rel));
                match scout(&dir, device(root), cancel, world, &mut budget) {
                    Scout::Clear => {}
                    Scout::Unknown => {
                        unsure.insert((row.state, own.rel.clone()));
                    }
                    Scout::Away => {
                        around.insert(own.rel.clone());
                        break;
                    }
                }
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    // rows held back by hidden folders alone, each counted once, and those
    // that could not be looked through
    let (mut hidden_back, mut unseen) = (0, 0);
    for row in &mut rows {
        let (list, own, around) = match row.state {
            State::OnlyLeft => (&l, &row.left, &around_l),
            State::OnlyRight => (&r, &row.right, &around_r),
            _ => continue,
        };
        let Some(own) = own else {
            continue;
        };
        if around.contains(&own.rel) {
            hidden_back += usize::from(!list.away.iter().any(|p| p.starts_with(&own.rel)));
        } else if unsure.contains(&(row.state, own.rel.clone())) {
            unseen += 1;
            row.state = State::Unknown;
            row.why = Some(Why::HiddenUnchecked);
            row.plan = dircmp::default_plan(State::Unknown);
        }
    }
    for row in &mut rows {
        // on one side only, and not known what is in it: copying it would
        // download it
        let (own, away) = match row.state {
            State::OnlyLeft => (&row.left, &around_l),
            State::OnlyRight => (&row.right, &around_r),
            _ => (&None, &around_l),
        };
        if own.as_ref().is_some_and(|e| away.contains(&e.rel)) {
            row.state = State::Unknown;
            row.why = Some(Why::NotDownloaded);
            row.plan = dircmp::default_plan(State::Unknown);
        }
        if !row.left.as_ref().is_some_and(|e| unread.contains(&e.rel)) {
            continue;
        }
        row.why = Some(Why::NotDownloaded);
        // size and time agree, but the bytes asked about were not seen
        if row.state == State::Same {
            row.state = State::Unknown;
            row.plan = dircmp::default_plan(State::Unknown);
        }
    }
    Some(Outcome {
        rows,
        skipped: l.skipped + r.skipped + unseen,
        not_downloaded: unread.len() + l.away.len() + r.away.len() + hidden_back,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dircmp::{State, Why};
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
    fn an_unreadable_root_is_an_error_not_an_empty_listing() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("nope");
        let l = list(&gone, Options::default());
        assert!(l.entries.is_empty());
        assert!(l.root_error.is_some());
        let out = go(&gone, t.path(), Options::default());
        assert!(out.rows.is_empty());
        assert!(out.error.as_deref().is_some_and(|e| !e.is_empty()));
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
        rx.recv_timeout(Duration::from_secs(30))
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
            &Progress::default(),
        )
        .unwrap()
    }

    #[test]
    fn run_compares_two_real_folders() {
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
            &Progress::default(),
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

    // ---- review fixes ----

    fn blocked_of(l: &Listing) -> Vec<(String, Why)> {
        let mut v: Vec<(String, Why)> = l
            .blocked
            .iter()
            .map(|b| (b.rel.to_string_lossy().replace('\\', "/"), b.why))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    #[cfg(unix)]
    fn running_as_root() -> bool {
        // SAFETY: geteuid has no arguments and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_subfolder_is_recorded_and_makes_an_unknown_row() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return; // root reads everything
        }
        let (l, r) = pair();
        put(l.path(), "data/x", "NEW", 9_000_100);
        put(r.path(), "data/x", "OLD", 9_000_000);
        put(l.path(), "ok", "k", 9_000_000);
        put(r.path(), "ok", "k", 9_000_000);
        let locked = r.path().join("data");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let lst = list(r.path(), Options::default());
        assert_eq!(blocked_of(&lst), [("data".into(), Why::Unreadable)]);
        assert!(lst.entries.iter().any(|e| e.rel == Path::new("data")));
        let out = go(l.path(), r.path(), Options::default());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let got: Vec<(String, State)> = out
            .rows
            .iter()
            .map(|r| (r.rel().to_string_lossy().into_owned(), r.state))
            .collect();
        assert_eq!(
            got,
            [("data".into(), State::Unknown), ("ok".into(), State::Same)]
        );
        assert!(out.rows[0].plan == crate::dircmp::Plan::Skip);
        assert!(out.skipped >= 1);
    }

    #[test]
    fn content_mode_does_not_read_a_file_that_is_not_downloaded_and_marks_it() {
        let (l, r) = pair();
        // same size and time: only the bytes could tell (and they differ)
        for name in ["한 글 it's.txt", "here.txt"] {
            put(l.path(), name, "AAA", 9_000_000);
            put(r.path(), name, "BBB", 9_000_000);
        }
        // newer on the left: the times still tell, only the bytes are left
        put(l.path(), "newer", "AAA", 9_000_100);
        put(r.path(), "newer", "BBB", 9_000_000);
        let opts = Options {
            content: true,
            ..Options::default()
        };
        let progress = Progress::default();
        // the right side of one and the left side of the other are away
        let away = |p: &Path, _: &fs::Metadata| {
            (p.starts_with(r.path()) && p.ends_with("한 글 it's.txt"))
                || (p.starts_with(l.path()) && p.ends_with("newer"))
        };
        let out = run_with(
            l.path(),
            r.path(),
            opts,
            NameRule::EXACT,
            &no(),
            &progress,
            &World {
                scout: Some(HIDDEN_CAP),
                device: &crate::search::device_of,
                away: &away,
            },
        )
        .unwrap();
        let row = |name: &str| {
            out.rows
                .iter()
                .find(|row| row.rel() == Path::new(name))
                .unwrap()
        };
        assert_eq!(row("한 글 it's.txt").state, State::Unknown);
        assert_eq!(row("한 글 it's.txt").why, Some(Why::NotDownloaded));
        assert_eq!(row("newer").state, State::LeftNewer);
        assert_eq!(row("newer").why, Some(Why::NotDownloaded));
        assert_eq!(row("here.txt").state, State::Differs);
        assert_eq!(row("here.txt").why, None);
        assert_eq!(out.not_downloaded, 2);
        assert_eq!(
            progress.content_done.load(Ordering::Relaxed),
            1,
            "only the pair on this computer was read"
        );
    }

    #[test]
    fn a_folder_that_is_not_downloaded_is_unknown_and_never_copied() {
        let (l, r) = pair();
        // away on the left, and what the right one holds is not "only there"
        put(l.path(), "both/x", "NEW", 9_000_100);
        put(r.path(), "both/x", "OLD", 9_000_000);
        put(r.path(), "both/y", "Y", 9_000_000);
        // on one side only: the folder itself, and one below
        put(l.path(), "한 글 it's/a", "A", 9_000_000);
        put(r.path(), "outer/inner/b", "B", 9_000_000);
        put(l.path(), "plain/c", "C", 9_000_000);
        let away = ["both", "한 글 it's", "inner"];
        let asked = std::cell::RefCell::new(Vec::new());
        let world = World {
            scout: Some(HIDDEN_CAP),
            device: &|p| {
                asked.borrow_mut().push(p.to_path_buf());
                Some(1)
            },
            away: &|p, m| {
                m.is_dir()
                    && away.iter().any(|n| p.ends_with(n))
                    && !p.starts_with(r.path().join("both"))
            },
        };
        let out = run_with(
            l.path(),
            r.path(),
            Options::default(),
            NameRule::EXACT,
            &no(),
            &Progress::default(),
            &world,
        )
        .unwrap();
        for row in &out.rows {
            let name = row.rel().to_string_lossy().into_owned();
            if name == "plain" {
                assert_eq!(row.state, State::OnlyLeft);
                continue;
            }
            assert_eq!(row.state, State::Unknown, "{name}");
            assert_eq!(row.why, Some(Why::NotDownloaded), "{name}");
            assert_eq!(row.plan, crate::dircmp::Plan::Skip, "{name}");
        }
        let mut names: Vec<_> = out.rows.iter().map(|r| r.rel().to_path_buf()).collect();
        names.sort();
        let want = ["both", "outer", "plain", "한 글 it's"].map(PathBuf::from);
        assert_eq!(names, want);
        assert_eq!(crate::dircmp::plan_copies(&out.rows).len(), 1);
        assert_eq!((out.not_downloaded, out.skipped), (3, 0));
        let asked = asked.borrow();
        assert!(!asked.contains(&l.path().join("한 글 it's")), "{asked:?}");
    }

    /// Not shown, but a copy of the folder around it would download it.
    #[test]
    fn a_hidden_folder_that_is_not_downloaded_keeps_the_one_around_it_uncopied() {
        let (l, r) = pair();
        put(l.path(), "outer/.x/a", "A", 9_000_000);
        put(l.path(), "plain/.y/b", "B", 9_000_000);
        let out = run_with(
            l.path(),
            r.path(),
            Options::default(),
            NameRule::EXACT,
            &no(),
            &Progress::default(),
            &World {
                scout: Some(HIDDEN_CAP),
                device: &|_| Some(1),
                away: &|p, _| p.ends_with("outer/.x"),
            },
        )
        .unwrap();
        let got: Vec<_> = out.rows.iter().map(|r| (r.rel(), r.state, r.why)).collect();
        let why = Some(Why::NotDownloaded);
        assert_eq!(
            got,
            [
                (Path::new("outer"), State::Unknown, why),
                (Path::new("plain"), State::OnlyLeft, None),
            ]
        );
        assert_eq!(out.not_downloaded, 1, "it holds back a shown row");
    }

    #[test]
    fn two_empty_files_are_the_same_with_nothing_to_download() {
        let (l, r) = pair();
        put(l.path(), "empty", "", 9_000_000);
        put(r.path(), "empty", "", 9_000_000);
        let opts = Options {
            content: true,
            ..Options::default()
        };
        let out = run_with(
            l.path(),
            r.path(),
            opts,
            NameRule::EXACT,
            &no(),
            &Progress::default(),
            &World {
                scout: Some(HIDDEN_CAP),
                device: &crate::search::device_of,
                away: &|p, _| p.starts_with(l.path()),
            },
        )
        .unwrap();
        assert_eq!(out.rows[0].state, State::Same);
        assert_eq!(out.rows[0].why, None);
        assert_eq!(out.not_downloaded, 0);
    }

    #[test]
    fn a_folder_on_another_device_is_listed_blocked_and_never_entered() {
        let (l, r) = pair();
        put(l.path(), "mnt/x", "NEW", 9_000_100);
        put(r.path(), "mnt/x", "OLD", 9_000_000);
        let dev = |p: &Path| {
            // the left mnt is "mounted": another device than its root
            Some(if p.ends_with("mnt") && p.starts_with(l.path()) {
                2
            } else {
                1
            })
        };
        let lst = list_tree_with(
            l.path(),
            Options::default(),
            &no(),
            &AtomicUsize::new(0),
            &World {
                scout: Some(HIDDEN_CAP),
                device: &dev,
                away: &|_, _| false,
            },
        )
        .unwrap();
        assert_eq!(rels(&lst), ["mnt"], "listed, not entered");
        assert_eq!(blocked_of(&lst), [("mnt".into(), Why::OtherDevice)]);
        let out = run_with(
            l.path(),
            r.path(),
            Options::default(),
            NameRule::EXACT,
            &no(),
            &Progress::default(),
            &World {
                scout: Some(HIDDEN_CAP),
                device: &dev,
                away: &|_, _| false,
            },
        )
        .unwrap();
        assert_eq!(out.rows.len(), 1);
        assert_eq!(out.rows[0].state, State::Unknown);
        assert_eq!(out.rows[0].why, Some(Why::OtherDevice));
        assert_eq!(out.rows[0].plan, crate::dircmp::Plan::Skip);
        assert!(out.skipped >= 1, "counted as not read");
    }

    #[test]
    fn a_hidden_folder_is_not_entered_and_is_unknown_only_when_one_side_shows_it() {
        let (l, r) = pair();
        put(l.path(), ".cfg/a", "1", 9_000_000);
        let lst = list(l.path(), Options::default());
        assert_eq!(rels(&lst), Vec::<String>::new());
        assert_eq!(blocked_of(&lst), [(".cfg".into(), Why::Hidden)]);
        // hidden on both: no row at all, whatever is inside
        put(r.path(), ".cfg/b", "2", 9_000_000);
        assert!(go(l.path(), r.path(), Options::default()).rows.is_empty());
        // hidden shown: compared as usual
        let on = Options {
            hidden: true,
            ..Options::default()
        };
        let out = go(l.path(), r.path(), on);
        assert_eq!(out.rows.len(), 2);
    }

    #[test]
    fn roots_that_are_the_same_or_nested_are_refused_but_siblings_are_not() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        let inner = a.join("in er");
        let b = t.path().join("b");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir(&b).unwrap();
        let same = go(&a, &a, Options::default());
        assert!(same.error.is_some() && same.rows.is_empty());
        let nested = go(&a, &inner, Options::default());
        assert!(nested.error.is_some());
        let nested = go(&inner, &a, Options::default());
        assert!(nested.error.is_some());
        assert!(go(&a, &b, Options::default()).error.is_none());
        // the same folder spelled another way (a trailing dot component)
        let dotted = a.join(".");
        assert!(go(&a, &dotted, Options::default()).error.is_some());
        #[cfg(unix)]
        {
            let link = t.path().join("link-to-a");
            std::os::unix::fs::symlink(&a, &link).unwrap();
            assert!(go(&a, &link, Options::default()).error.is_some());
        }
    }

    #[test]
    fn content_progress_counts_the_pairs_it_reads() {
        let (l, r) = pair();
        for n in ["a", "b", "c"] {
            put(l.path(), n, "same", 9_000_000);
            put(r.path(), n, "same", 9_000_000);
        }
        put(l.path(), "other", "x", 9_000_000);
        put(r.path(), "other", "yy", 9_000_000);
        let prog = Progress::default();
        let opts = Options {
            content: true,
            ..Options::default()
        };
        run(l.path(), r.path(), opts, NameRule::EXACT, &no(), &prog).unwrap();
        assert_eq!(prog.content_total.load(Ordering::Relaxed), 3);
        assert_eq!(prog.content_done.load(Ordering::Relaxed), 3);
    }

    fn put(root: &Path, rel: &str, text: &str, secs: u64) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        set_mtime(&p, secs);
    }

    #[test]
    fn a_root_that_cannot_be_resolved_is_refused_naming_it() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("no such 한글 root");
        for (l, r) in [(gone.as_path(), t.path()), (t.path(), gone.as_path())] {
            let out = go(l, r, Options::default());
            let msg = out.error.expect("refused");
            assert!(msg.contains("no such 한글 root"), "{msg}");
            assert!(out.rows.is_empty());
        }
    }

    #[test]
    fn alias202_listing_and_content_compare_read_each_look_alike() {
        use crate::testutil::AliasDir;
        let (l, r) = (AliasDir::new(), AliasDir::new());
        l.nested("");
        r.nested("");
        // same sizes, other bytes, for the two that end in a dot
        r.file("a.txt.", "B-dot");
        r.file("foo./x", "Y-foo-dot!");
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(5_000_000);
        for d in [&l, &r] {
            for (rel, _) in crate::testutil::NESTED {
                std::fs::File::options()
                    .write(true)
                    .open(d.at(rel))
                    .unwrap()
                    .set_modified(t0)
                    .unwrap();
            }
        }
        let tree = list(l.root(), Options::default());
        let size = |rel: &str| {
            tree.entries
                .iter()
                .find(|e| e.rel == Path::new(rel))
                .map(|e| e.size)
        };
        assert_eq!(size("a.txt"), Some(1));
        assert_eq!(size("a.txt."), Some(5));
        assert_eq!(size("foo/x"), Some(5));
        assert_eq!(size("foo./x"), Some(10));
        let opts = Options {
            content: true,
            ..Options::default()
        };
        let out = run(
            l.root(),
            r.root(),
            opts,
            NameRule::platform(),
            &no(),
            &Progress::default(),
        )
        .unwrap();
        let state = |rel: &str| {
            out.rows
                .iter()
                .find(|row| row.rel() == Path::new(rel))
                .map(|row| row.state)
        };
        use crate::dircmp::State;
        assert_eq!(state("a.txt"), Some(State::Same));
        assert_eq!(state("foo/x"), Some(State::Same));
        assert_eq!(state("a.txt."), Some(State::Differs));
        assert_eq!(state("foo./x"), Some(State::Differs));
    }

    #[test]
    fn a_folder_not_downloaded_deep_in_a_hidden_one_keeps_its_folder_uncopied() {
        let (l, r) = pair();
        put(l.path(), "outer/sub/.x/y/far/a", "A", 9_000_000);
        put(r.path(), "other/.z/far/a", "A", 9_000_000);
        let listed = std::cell::RefCell::new(Vec::new());
        let out = run_with(
            l.path(),
            r.path(),
            Options::default(),
            NameRule::EXACT,
            &no(),
            &Progress::default(),
            &World {
                scout: Some(HIDDEN_CAP),
                device: &|p| {
                    listed.borrow_mut().push(p.to_path_buf());
                    Some(1)
                },
                away: &|p, _| p.ends_with("far"),
            },
        )
        .unwrap();
        let got: Vec<_> = out.rows.iter().map(|r| (r.rel(), r.state, r.why)).collect();
        let why = Some(Why::NotDownloaded);
        assert_eq!(
            got,
            [
                (Path::new("other"), State::Unknown, why),
                (Path::new("outer"), State::Unknown, why),
            ]
        );
        // what holds a shown row back is counted
        assert_eq!(out.not_downloaded, 2);
        // the folder that is away is not gone into
        let listed = listed.borrow();
        assert!(!listed.iter().any(|p| p.ends_with("far")), "{listed:?}");
    }

    /// `outer` on the left only, compared with `scout` for its hidden folders.
    fn scouted(l: &Path, r: &Path, scout: Option<usize>, away: &dyn Fn(&Path) -> bool) -> Outcome {
        run_with(
            l,
            r,
            Options::default(),
            NameRule::EXACT,
            &no(),
            &Progress::default(),
            &World {
                device: &|_| Some(1),
                away: &|p, _| away(p),
                scout,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_hidden_folder_too_big_to_look_through_is_unknown() {
        let (l, r) = pair();
        for n in 0..9 {
            put(l.path(), &format!("outer/.x/{n}"), "A", 9_000_000);
        }
        let out = scouted(l.path(), r.path(), Some(3), &|_| false);
        assert_eq!(out.rows[0].state, State::Unknown);
        assert_eq!(out.rows[0].why, Some(Why::HiddenUnchecked));
        assert_eq!((out.skipped, out.not_downloaded), (1, 0));
        let out = scouted(l.path(), r.path(), Some(100), &|_| false);
        assert_eq!(out.rows[0].state, State::OnlyLeft, "control");
    }

    #[cfg(unix)]
    #[test]
    fn a_hidden_folder_that_cannot_be_read_is_unknown() {
        use std::os::unix::fs::PermissionsExt;
        let (l, r) = pair();
        put(l.path(), "outer/.x/locked/a", "A", 9_000_000);
        let locked = l.path().join("outer/.x/locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let root = fs::read_dir(&locked).is_ok();
        let out = scouted(l.path(), r.path(), Some(100), &|_| false);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        if !root {
            assert_eq!(out.rows[0].state, State::Unknown);
            assert_eq!(out.rows[0].why, Some(Why::HiddenUnchecked));
        }
    }

    #[test]
    fn hidden_folders_are_not_looked_into_where_nothing_marks_an_entry() {
        let (l, r) = pair();
        put(l.path(), "outer/.x/far/a", "A", 9_000_000);
        let out = scouted(l.path(), r.path(), None, &|p| p.ends_with("far"));
        assert_eq!(out.rows[0].state, State::OnlyLeft);
    }

    #[test]
    fn the_hidden_folders_of_all_rows_share_one_budget() {
        let (l, r) = pair();
        for d in ["a", "b"] {
            for n in 0..3 {
                put(l.path(), &format!("{d}/.x/{n}"), "A", 9_000_000);
            }
        }
        put(l.path(), "c/plain", "A", 9_000_000);
        let out = scouted(l.path(), r.path(), Some(4), &|_| false);
        let got: Vec<_> = out.rows.iter().map(|r| (r.rel(), r.state, r.why)).collect();
        assert_eq!(
            got,
            [
                (Path::new("a"), State::OnlyLeft, None),
                (Path::new("b"), State::Unknown, Some(Why::HiddenUnchecked)),
                // nothing to look through: not held back
                (Path::new("c"), State::OnlyLeft, None),
            ]
        );
    }

    #[test]
    fn a_row_held_back_by_hidden_folders_is_counted_once() {
        let (l, r) = pair();
        put(l.path(), "outer/.x/a", "A", 9_000_000);
        put(l.path(), "outer/.y/a", "A", 9_000_000);
        let out = scouted(l.path(), r.path(), Some(100), &|p| {
            p.ends_with("outer/.x") || p.ends_with("outer/.y")
        });
        assert_eq!(out.not_downloaded, 1);
        // one that is counted already for a folder it shows is not counted again
        put(l.path(), "outer/shown/a", "A", 9_000_000);
        let out = scouted(l.path(), r.path(), Some(100), &|p| {
            p.ends_with("outer/.x") || p.ends_with("shown")
        });
        assert_eq!(out.not_downloaded, 1);
    }

    // ---- `._` companions, as on exFAT (HDIR-386) ----

    fn on_exfat<T>(f: impl FnOnce() -> T) -> T {
        crate::apple_double::with_look(crate::apple_double::exfat_look, f)
    }

    fn companion(root: &Path, rel: &str) {
        crate::apple_double::write_companion(root.join(rel));
    }

    /// Companions of a file and a folder, an orphan and the user's own file.
    fn with_companions() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        put(t.path(), "한 글 it's", "x", 9_000_000);
        put(t.path(), "sub/g", "g", 9_000_000);
        put(t.path(), "mine", "m", 9_000_000);
        put(t.path(), "._mine", "my own text", 9_000_000);
        for c in ["._한 글 it's", "._sub", "sub/._g", "._gone"] {
            companion(t.path(), c);
        }
        t
    }

    #[test]
    fn a_companion_is_not_listed_but_an_orphan_and_the_users_file_are() {
        let t = with_companions();
        let opts = Options {
            hidden: true,
            ..Options::default()
        };
        let l = on_exfat(|| list(t.path(), opts));
        assert_eq!(
            rels(&l),
            ["._gone", "._mine", "mine", "sub", "sub/g", "한 글 it's"]
        );
        assert_eq!((l.skipped, l.blocked.len()), (0, 0));
        // without hidden files, as before
        let off = on_exfat(|| list(t.path(), Options::default()));
        assert_eq!(rels(&off), ["mine", "sub", "sub/g", "한 글 it's"]);
        assert_eq!((off.skipped, off.blocked.len()), (0, 0));
    }

    #[test]
    fn a_copy_with_companions_compares_the_same() {
        let (l, r) = pair();
        put(l.path(), "sub/g", "g", 9_000_000);
        put(r.path(), "sub/g", "g", 9_000_000);
        companion(r.path(), "._sub");
        companion(r.path(), "sub/._g");
        for hidden in [false, true] {
            let opts = Options {
                hidden,
                ..Options::default()
            };
            let out = on_exfat(|| go(l.path(), r.path(), opts));
            let got: Vec<_> = out.rows.iter().map(|r| (r.state, r.why)).collect();
            assert_eq!(got, [(State::Same, None)], "hidden {hidden}");
            assert_eq!(out.skipped, 0);
        }
    }

    /// Companions take none of the entries the hidden folders may use.
    #[test]
    fn companions_in_a_hidden_folder_do_not_make_its_folder_unknown() {
        let (l, r) = pair();
        for n in ["a", "b", "c"] {
            put(l.path(), &format!("outer/.x/{n}"), "A", 9_000_000);
            companion(l.path(), &format!("outer/.x/._{n}"));
        }
        let out = on_exfat(|| scouted(l.path(), r.path(), Some(3), &|_| false));
        assert_eq!(out.rows[0].state, State::OnlyLeft);
        assert_eq!(out.skipped, 0);
        // the user's own file counts like any other
        fs::write(l.path().join("outer/.x/._a"), "my own text").unwrap();
        let out = on_exfat(|| scouted(l.path(), r.path(), Some(3), &|_| false));
        assert_eq!(out.rows[0].why, Some(Why::HiddenUnchecked));
    }
}
