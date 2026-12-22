//! Disk usage of a folder's direct children (ncdu / dust style): the size
//! of each file, and the recursive total of each folder, counted by a few
//! worker threads that report as they go. Pure aggregation and the worker;
//! the pane that shows it is `du_view`.
//!
//! What is counted: allocated blocks (`st_blocks * 512`, like `du`) on unix,
//! the apparent length elsewhere. A hardlinked file counts once per run
//! (unix), under the sibling a worker reaches first: with several workers
//! that depends on timing, so the split between two folders that share a
//! file can differ from run to run (the total does not). Symlinks (on
//! Windows also junctions) are not followed (the link itself counts). A folder on
//! another device is not entered (see `pwalk::may_enter`): it counts only
//! itself and is marked. What cannot be read counts as far as it can be
//! read and is marked with an error count; the run never fails for it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{AcqRel, Acquire};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::pwalk;

/// The sizes are allocated blocks (else the apparent length).
pub const ALLOCATED: bool = cfg!(unix);

/// How often a worker reports a folder that is still being counted.
const REPORT_EVERY: Duration = Duration::from_millis(40);

/// A folder being listed looks at the clock every this many entries.
const PROGRESS_CHECK: usize = 64;

/// How long an idle worker waits before it looks at the cancel flag.
const IDLE_LOOK: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Link,
    Other,
}

/// One direct child of the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: OsString,
    pub kind: Kind,
    pub size: u64,
    /// Entries that could not be read (inside a folder).
    pub errors: u32,
    /// The size is final.
    pub done: bool,
    /// A folder on another device: not entered.
    pub other_dev: bool,
    /// A folder seen before in this run (a bind mount, a loop): not
    /// entered, counted as 0.
    pub dup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// The children, first (a folder's size so far is its own).
    Listed(Vec<Row>),
    /// A child's size so far (only grows) or at its end.
    Size {
        id: usize,
        size: u64,
        errors: u32,
        done: bool,
    },
    /// Entries of the folder itself that could not be read.
    Unreadable(u32),
    /// The run is over: everything counted, or `cancelled`, or the folder
    /// itself could not be read (`error`).
    End {
        cancelled: bool,
        error: Option<String>,
    },
}

/// What an entry takes: allocated bytes on unix, its length elsewhere.
pub fn entry_size(md: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        md.len()
    }
}

/// The device of an entry (None where there is no such thing).
fn dev_of(md: &Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(md.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

/// The identity of an inode; none where the inode number tells nothing
/// (some FUSE and network filesystems report 0 for every entry).
#[cfg(any(unix, test))]
fn key_of(dev: u64, ino: u64) -> Option<(u64, u64)> {
    (ino != 0).then_some((dev, ino))
}

/// `(device, inode)` of a file that has other names, so it counts once.
fn link_key(md: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (md.nlink() > 1 && !md.is_dir())
            .then(|| key_of(md.dev(), md.ino()))
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

/// What was counted already in one run: files with other names and
/// folders (a folder seen twice is a bind mount or a loop).
#[derive(Default)]
pub struct Seen(Mutex<HashSet<(u64, u64)>>);

impl Seen {
    /// True the first time `key` is told (and always for `None`).
    pub fn first(&self, key: Option<(u64, u64)>) -> bool {
        key.is_none_or(|k| self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(k))
    }
}

/// `(device, inode)` of a folder, so one reached twice is entered once.
fn dir_key(md: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        key_of(md.dev(), md.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

/// Take `msg` into `rows`: sizes only grow, a finished row stays so.
pub fn apply(rows: &mut Vec<Row>, msg: &Msg) {
    match msg {
        Msg::Listed(list) => *rows = list.clone(),
        Msg::Size {
            id,
            size,
            errors,
            done,
        } => {
            if let Some(r) = rows.get_mut(*id) {
                // a finished row keeps its size; an error found later (a
                // remote run reads its errors apart from its sizes) counts
                r.errors = r.errors.max(*errors);
                if !r.done {
                    r.size = r.size.max(*size);
                    r.done = *done;
                }
            }
        }
        Msg::Unreadable(_) | Msg::End { .. } => {}
    }
}

/// [`apply`] that takes the message: a long listing is moved, not copied.
pub fn apply_owned(rows: &mut Vec<Row>, msg: Msg) {
    match msg {
        Msg::Listed(list) => *rows = list,
        other => apply(rows, &other),
    }
}

/// The rows' order on screen: biggest first, then by name.
pub fn sort_order(rows: &[Row]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|&a, &b| {
        rows[b]
            .size
            .cmp(&rows[a].size)
            .then_with(|| rows[a].name.cmp(&rows[b].name))
    });
    order
}

/// `size` as a share of `total`: "12.3%", "100%", "<0.1%", "0%".
pub fn percent_text(size: u64, total: u64) -> String {
    if size == 0 || total == 0 {
        return "0%".into();
    }
    let tenths = (u128::from(size) * 1000 / u128::from(total)) as u64;
    match tenths {
        0 => "<0.1%".into(),
        1000.. => "100%".into(),
        t => format!("{}.{}%", t / 10, t % 10),
    }
}

/// A bar `width` cells wide: `size` against `max`, at least one cell for
/// anything that is not empty.
pub fn bar_text(size: u64, max: u64, width: usize) -> String {
    let filled = if size == 0 || max == 0 || width == 0 {
        0
    } else {
        let f = (u128::from(size) * width as u128 + u128::from(max) / 2) / u128::from(max);
        (f as usize).clamp(1, width.max(1))
    };
    let mut s = "█".repeat(filled);
    s.push_str(&"░".repeat(width - filled));
    s
}

/// Count the children of `root`, sending what is found to `send` (called
/// from several threads). Returns when everything is counted or `cancel`
/// was seen; the last message is always `Msg::End`.
pub fn run(root: &Path, cancel: &AtomicBool, threads: usize, send: &(dyn Fn(Msg) + Sync)) {
    run_with(
        root,
        cancel,
        threads,
        send,
        &|md, _| dir_key(md),
        &read_ents,
    );
}

/// One entry of a folder as a listing gives it.
pub struct Ent {
    pub name: OsString,
    pub path: PathBuf,
    /// The entry's own metadata (links not followed).
    pub md: std::io::Result<Metadata>,
}

/// The entries of a listing, each possibly unreadable.
pub type EntIter = Box<dyn Iterator<Item = std::io::Result<Ent>>>;

/// How a folder is listed (tests feed their own).
pub type ListFn<'a> = dyn Fn(&Path) -> std::io::Result<EntIter> + Sync + 'a;

/// The listing of the file system.
fn read_ents(dir: &Path) -> std::io::Result<EntIter> {
    Ok(Box::new(std::fs::read_dir(dir)?.map(|e| {
        e.map(|e| Ent {
            name: e.file_name(),
            path: e.path(),
            md: e.metadata(),
        })
    })))
}

/// What identifies a folder (and where it is), so one reached twice is told.
pub type DirKeyFn = dyn Fn(&Metadata, &Path) -> Option<(u64, u64)> + Sync;

/// [`run`] with the folder identity given (tests feed duplicates).
pub fn run_with(
    root: &Path,
    cancel: &AtomicBool,
    threads: usize,
    send: &(dyn Fn(Msg) + Sync),
    dir_key: &DirKeyFn,
    list: &ListFn,
) {
    walk(
        root,
        cancel,
        threads,
        send,
        dir_key,
        list,
        &AtomicUsize::new(0),
    );
}

/// [`run_with`] that counts in `idle` how often a worker woke with nothing
/// to do.
fn walk(
    root: &Path,
    cancel: &AtomicBool,
    threads: usize,
    send: &(dyn Fn(Msg) + Sync),
    dir_key: &DirKeyFn,
    list: &ListFn,
    idle: &AtomicUsize,
) {
    let end = |error: Option<String>| Msg::End {
        cancelled: cancel.load(Relaxed),
        error,
    };
    let root_md = std::fs::symlink_metadata(root);
    let listing = match list(root) {
        Ok(l) => l,
        Err(e) => return send(end(Some(e.to_string()))),
    };
    // only the root's device (a folder search may also enter the home's)
    let allowed: Vec<u64> = root_md.iter().filter_map(dev_of).collect();
    let seen = Seen::default();
    // the root itself: a bind mount of it below it is a loop
    if let Ok(md) = &root_md {
        seen.first(dir_key(md, root));
    }
    let first_sight = |md: &Metadata| seen.first(link_key(md));
    let mut root_errors = 0u32;
    let mut rows: Vec<Row> = Vec::new();
    let mut dirs: Vec<(usize, PathBuf)> = Vec::new();
    for ent in listing {
        if cancel.load(Relaxed) {
            return send(end(None));
        }
        let Ok(ent) = ent else {
            root_errors += 1;
            continue;
        };
        let path = ent.path;
        let mut row = Row {
            name: ent.name,
            kind: Kind::Other,
            size: 0,
            errors: 0,
            done: true,
            other_dev: false,
            dup: false,
        };
        match ent.md {
            Err(_) => row.errors = 1,
            Ok(md) => {
                if md.is_dir() {
                    row.kind = Kind::Dir;
                    // a folder seen before (a bind mount, a loop) counts once
                    let new = seen.first(dir_key(&md, &path));
                    row.dup = !new;
                    row.size = if new { entry_size(&md) } else { 0 };
                    let enter = new && pwalk::may_enter(&allowed, &|_| dev_of(&md), &path);
                    row.other_dev = new && !enter;
                    row.done = !enter;
                    if enter {
                        dirs.push((rows.len(), path));
                    }
                } else {
                    row.kind = if md.file_type().is_symlink() {
                        Kind::Link
                    } else if md.is_file() {
                        Kind::File
                    } else {
                        Kind::Other
                    };
                    row.size = if first_sight(&md) { entry_size(&md) } else { 0 };
                }
            }
        }
        rows.push(row);
    }
    let sizes: Vec<AtomicU64> = rows.iter().map(|r| AtomicU64::new(r.size)).collect();
    let errors: Vec<AtomicU32> = rows.iter().map(|r| AtomicU32::new(r.errors)).collect();
    let open: Vec<AtomicUsize> = rows
        .iter()
        .map(|r| AtomicUsize::new(usize::from(r.kind == Kind::Dir && !r.done)))
        .collect();
    let outstanding = AtomicUsize::new(dirs.len());
    let stack = Mutex::new(dirs);
    // idle workers wait here for a job (or the end), not poll
    let more = Condvar::new();
    send(Msg::Listed(rows));
    if root_errors > 0 {
        send(Msg::Unreadable(root_errors));
    }
    // the next folder to count; None when all is counted or cancelled
    let take = || {
        let mut jobs = stack.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.load(Relaxed) {
                return None;
            }
            if let Some(job) = jobs.pop() {
                return Some(job);
            }
            if outstanding.load(Acquire) == 0 {
                return None;
            }
            idle.fetch_add(1, Relaxed);
            // a cancel is only a flag: look at it now and then
            jobs = more
                .wait_timeout(jobs, IDLE_LOOK)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    };
    let work = || {
        let mut last = Instant::now();
        loop {
            let Some((id, path)) = take() else {
                return;
            };
            let mut size = 0u64;
            let mut bad = 0u32;
            let mut sub: Vec<(usize, PathBuf)> = Vec::new();
            match list(&path) {
                Err(_) => bad += 1,
                Ok(rd) => {
                    for (n, ent) in rd.enumerate() {
                        if cancel.load(Relaxed) {
                            break;
                        }
                        // a long folder shows how far it is
                        if n % PROGRESS_CHECK == PROGRESS_CHECK - 1
                            && last.elapsed() >= REPORT_EVERY
                        {
                            last = Instant::now();
                            send(Msg::Size {
                                id,
                                size: sizes[id].load(Acquire) + size,
                                errors: errors[id].load(Acquire) + bad,
                                done: false,
                            });
                        }
                        let Ok(ent) = ent else {
                            bad += 1;
                            continue;
                        };
                        // not following links: the entry's own metadata
                        let Ok(md) = ent.md else {
                            bad += 1;
                            continue;
                        };
                        if md.is_dir() {
                            // a folder seen before (a bind mount, a loop) is
                            // not counted or entered again
                            if !seen.first(dir_key(&md, &ent.path)) {
                                continue;
                            }
                            size += entry_size(&md);
                            if pwalk::may_enter(&allowed, &|_| dev_of(&md), &ent.path) {
                                sub.push((id, ent.path));
                            }
                        } else if first_sight(&md) {
                            size += entry_size(&md);
                        }
                    }
                }
            }
            // counted before the folder itself ends, so `open` never
            // reaches zero while a part of it is still queued
            open[id].fetch_add(sub.len(), AcqRel);
            outstanding.fetch_add(sub.len(), AcqRel);
            if !sub.is_empty() {
                let mut jobs = stack.lock().unwrap_or_else(|e| e.into_inner());
                jobs.extend(sub);
                more.notify_all();
            }
            sizes[id].fetch_add(size, AcqRel);
            errors[id].fetch_add(bad, AcqRel);
            let done = open[id].fetch_sub(1, AcqRel) == 1;
            if done || last.elapsed() >= REPORT_EVERY {
                last = Instant::now();
                send(Msg::Size {
                    id,
                    size: sizes[id].load(Acquire),
                    errors: errors[id].load(Acquire),
                    done,
                });
            }
            if outstanding.fetch_sub(1, AcqRel) == 1 {
                // all counted: wake the idle ones to leave (under the lock,
                // so none is between its check and its wait)
                let _jobs = stack.lock().unwrap_or_else(|e| e.into_inner());
                more.notify_all();
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads.clamp(1, pwalk::MAX_THREADS) {
            s.spawn(work);
        }
        work();
    });
    send(end(None));
}

/// A run on a worker thread. Dropping it cancels the run; the thread is
/// never joined (a folder on a dead mount may hold it).
pub struct Scan {
    pub rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    /// Also called on cancel: a remote run kills its `ssh` child with it.
    stop: Option<Box<dyn Fn() + Send + Sync>>,
    /// Alive as long as the worker thread is (a local run only: a remote
    /// one is killed with its `ssh`).
    live: Weak<()>,
}

impl Scan {
    pub fn spawn(root: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let failed = tx.clone();
        let token = Arc::new(());
        let live = Arc::downgrade(&token);
        let spawned = std::thread::Builder::new()
            .name("hdir-du".into())
            .spawn(move || {
                let _alive = token;
                let stop = Arc::clone(&flag);
                // nobody listens any more: stop counting
                let send = move |m: Msg| {
                    if tx.send(m).is_err() {
                        stop.store(true, Relaxed);
                    }
                };
                run(&root, &flag, pwalk::MAX_THREADS, &send);
            });
        if let Err(e) = spawned {
            let _ = failed.send(Msg::End {
                cancelled: false,
                error: Some(e.to_string()),
            });
        }
        Self {
            rx,
            cancel,
            stop: None,
            live,
        }
    }

    /// A handle that tells whether the worker thread still runs after the
    /// scan is gone.
    pub fn live(&self) -> Weak<()> {
        self.live.clone()
    }

    /// Does the worker thread still run (it may be stuck on a dead mount
    /// long after the scan was cancelled)?
    pub fn thread_runs(&self) -> bool {
        self.live.strong_count() > 0
    }

    /// A scan run by someone else (the remote one): `stop` is called when
    /// it is cancelled or dropped, besides setting `cancel`.
    pub fn with_stop(
        rx: Receiver<Msg>,
        cancel: Arc<AtomicBool>,
        stop: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            rx,
            cancel,
            stop: Some(Box::new(stop)),
            live: Weak::new(),
        }
    }

    /// A scan fed by hand (tests).
    pub fn detached(rx: Receiver<Msg>) -> Self {
        Self {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stop: None,
            live: Weak::new(),
        }
    }

    /// A scan whose thread is the holder of `token` (tests).
    #[cfg(test)]
    pub fn held_by(mut self, token: &Arc<()>) -> Self {
        self.live = Arc::downgrade(token);
        self
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
        if let Some(stop) = &self.stop {
            stop();
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    /// The panels hold real paths (macOS: /private/var, not /var).
    fn root_of(t: &tempfile::TempDir) -> PathBuf {
        t.path().canonicalize().unwrap()
    }

    fn row(name: &str, size: u64) -> Row {
        Row {
            name: name.into(),
            kind: Kind::File,
            size,
            errors: 0,
            done: true,
            other_dev: false,
            dup: false,
        }
    }

    /// Run to the end on `threads`, the rows as the pane would have them.
    fn count(root: &Path, threads: usize) -> (Vec<Row>, Msg) {
        let rows = Mutex::new(Vec::new());
        let end = Mutex::new(None);
        let cancel = AtomicBool::new(false);
        run(root, &cancel, threads, &|m| {
            if matches!(m, Msg::End { .. }) {
                *end.lock().unwrap() = Some(m);
            } else {
                apply(&mut rows.lock().unwrap(), &m);
            }
        });
        (
            rows.into_inner().unwrap(),
            end.into_inner().unwrap().expect("an End message"),
        )
    }

    fn by_name<'a>(rows: &'a [Row], name: &str) -> &'a Row {
        rows.iter().find(|r| r.name == name).unwrap()
    }

    fn own(p: &Path) -> u64 {
        entry_size(&fs::symlink_metadata(p).unwrap())
    }

    fn write(p: &Path, bytes: usize) {
        fs::write(p, vec![b'x'; bytes]).unwrap();
    }

    #[test]
    fn the_sizes_of_files_and_nested_folders_add_up() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        write(&r.join("big.bin"), 300_000);
        fs::create_dir_all(r.join("a/b/c")).unwrap();
        write(&r.join("a/one"), 10_000);
        write(&r.join("a/b/two"), 20_000);
        write(&r.join("a/b/c/three"), 30_000);
        fs::create_dir(r.join("empty")).unwrap();
        for threads in [1, 4] {
            let (rows, end) = count(&r, threads);
            assert_eq!(
                end,
                Msg::End {
                    cancelled: false,
                    error: None
                }
            );
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|r| r.done && r.errors == 0));
            let big = by_name(&rows, "big.bin");
            assert_eq!((big.kind, big.size), (Kind::File, own(&r.join("big.bin"))));
            let a = by_name(&rows, "a");
            let want = own(&r.join("a"))
                + own(&r.join("a/one"))
                + own(&r.join("a/b"))
                + own(&r.join("a/b/two"))
                + own(&r.join("a/b/c"))
                + own(&r.join("a/b/c/three"));
            assert_eq!((a.kind, a.size), (Kind::Dir, want), "{threads} threads");
            let e = by_name(&rows, "empty");
            assert_eq!(e.size, own(&r.join("empty")), "an empty folder is itself");
        }
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_the_one_error_not_a_panic() {
        let t = tempfile::tempdir().unwrap();
        let (rows, end) = count(&root_of(&t).join("missing"), 2);
        assert!(rows.is_empty());
        assert!(matches!(end, Msg::End { error: Some(_), .. }), "{end:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_hardlinked_file_counts_once_in_the_whole_run() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("a")).unwrap();
        fs::create_dir_all(r.join("b")).unwrap();
        write(&r.join("a/x"), 200_000);
        fs::hard_link(r.join("a/x"), r.join("b/y")).unwrap();
        write(&r.join("top"), 100_000);
        fs::hard_link(r.join("top"), r.join("top2")).unwrap();
        for threads in [1, 4] {
            let (rows, _) = count(&r, threads);
            let total: u64 = rows.iter().map(|r| r.size).sum();
            let want =
                own(&r.join("a")) + own(&r.join("b")) + own(&r.join("a/x")) + own(&r.join("top"));
            assert_eq!(total, want, "{threads} threads");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_counts_as_itself_and_is_not_followed() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        let outside = tempfile::tempdir().unwrap();
        write(&outside.path().join("huge"), 500_000);
        std::os::unix::fs::symlink(outside.path(), r.join("link")).unwrap();
        fs::create_dir(r.join("d")).unwrap();
        std::os::unix::fs::symlink(outside.path(), r.join("d/inner")).unwrap();
        let (rows, _) = count(&r, 2);
        let link = by_name(&rows, "link");
        assert_eq!(link.kind, Kind::Link);
        assert_eq!(link.size, own(&r.join("link")));
        assert!(link.size < 100_000);
        let d = by_name(&rows, "d");
        assert_eq!(d.size, own(&r.join("d")) + own(&r.join("d/inner")));
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_is_marked_and_the_run_completes() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("d/locked")).unwrap();
        write(&r.join("d/readable"), 50_000);
        write(&r.join("d/locked/hidden"), 50_000);
        fs::set_permissions(r.join("d/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = fs::read_dir(r.join("d/locked")).is_err();
        let (rows, end) = count(&r, 2);
        fs::set_permissions(r.join("d/locked"), fs::Permissions::from_mode(0o755)).unwrap();
        if !unreadable {
            return; // root reads everything
        }
        assert!(matches!(
            end,
            Msg::End {
                cancelled: false,
                error: None
            }
        ));
        let d = by_name(&rows, "d");
        assert!(d.done && d.errors == 1, "{d:?}");
        assert!(
            d.size >= own(&r.join("d/readable")),
            "what can be read counts"
        );
    }

    #[test]
    fn a_cancel_stops_the_run_before_everything_is_counted() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        for i in 0..60 {
            let d = r.join(format!("d{i}/x/y"));
            fs::create_dir_all(&d).unwrap();
            write(&d.join("f"), 10);
        }
        let cancel = AtomicBool::new(false);
        let last = Mutex::new(None);
        let rows = Mutex::new(Vec::new());
        run(&r, &cancel, 1, &|m| {
            match &m {
                // cancelled as soon as the children are known
                Msg::Listed(_) => cancel.store(true, Relaxed),
                Msg::End { .. } => *last.lock().unwrap() = Some(m.clone()),
                Msg::Size { .. } | Msg::Unreadable(_) => {}
            }
            apply(&mut rows.lock().unwrap(), &m);
        });
        let rows = rows.into_inner().unwrap();
        assert_eq!(rows.len(), 60);
        assert!(rows.iter().all(|r| !r.done), "nothing was counted");
        assert_eq!(
            last.into_inner().unwrap(),
            Some(Msg::End {
                cancelled: true,
                error: None
            })
        );
    }

    #[test]
    fn a_cancelled_scan_thread_ends_promptly_and_closes_its_channel() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        for i in 0..40 {
            fs::create_dir_all(r.join(format!("d{i}/x"))).unwrap();
        }
        let scan = Scan::spawn(r);
        scan.cancel();
        let start = Instant::now();
        while scan.rx.recv_timeout(Duration::from_secs(30)).is_ok() {}
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_dropped_receiver_stops_the_worker() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("d")).unwrap();
        let scan = Scan::spawn(r);
        let cancel = Arc::clone(&scan.cancel);
        drop(scan);
        assert!(cancel.load(Relaxed), "dropping cancels");
    }

    #[test]
    fn a_folder_or_file_is_first_seen_once_and_no_key_is_always_new() {
        let seen = Seen::default();
        assert!(seen.first(Some((1, 10))));
        assert!(!seen.first(Some((1, 10))), "the same inode again");
        assert!(seen.first(Some((2, 10))), "another device");
        assert!(seen.first(Some((1, 11))));
        assert!(seen.first(None) && seen.first(None));
    }

    #[cfg(unix)]
    #[test]
    fn a_folders_key_is_its_device_and_inode_and_differs_between_folders() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir(r.join("a")).unwrap();
        fs::create_dir(r.join("b")).unwrap();
        let md = |p: &str| fs::symlink_metadata(r.join(p)).unwrap();
        let (a, b) = (md("a"), md("b"));
        assert_eq!(dir_key(&a), Some((a.dev(), a.ino())));
        assert_ne!(dir_key(&a), dir_key(&b));
        assert_eq!(
            dir_key(&a),
            dir_key(&md("a")),
            "the same folder, the same key"
        );
    }

    #[test]
    fn an_inode_number_of_zero_tells_nothing() {
        assert_eq!(key_of(1, 0), None, "a FUSE mount that numbers nothing");
        assert_eq!(key_of(0, 5), Some((0, 5)));
        assert_eq!(key_of(3, 9), Some((3, 9)));
    }

    /// Folders named `dup…` are all the same folder.
    fn dup_names(md: &Metadata, p: &Path) -> Option<(u64, u64)> {
        match p.file_name().and_then(|n| n.to_str()) {
            Some(n) if n.starts_with("dup") => Some((7, 7)),
            _ => dir_key(md),
        }
    }

    fn count_with(root: &Path, threads: usize) -> Vec<Row> {
        let rows = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        run_with(
            root,
            &cancel,
            threads,
            &|m| apply(&mut rows.lock().unwrap(), &m),
            &dup_names,
            &read_ents,
        );
        rows.into_inner().unwrap()
    }

    #[test]
    fn a_folder_reached_twice_at_the_top_is_entered_once_and_marked() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        for d in ["dup1", "dup2", "real"] {
            fs::create_dir(r.join(d)).unwrap();
            write(&r.join(d).join("f"), 100_000);
        }
        for threads in [1, 4] {
            let rows = count_with(&r, threads);
            let dups: Vec<&Row> = rows.iter().filter(|r| r.dup).collect();
            assert_eq!(dups.len(), 1, "{threads} threads: {rows:?}");
            let dup = dups[0];
            assert_eq!((dup.kind, dup.size, dup.done), (Kind::Dir, 0, true));
            assert!(!dup.other_dev);
            let whole = own(&r.join("real")) + own(&r.join("real/f"));
            let counted: Vec<u64> = rows.iter().filter(|r| !r.dup).map(|r| r.size).collect();
            assert_eq!(counted, [whole, whole], "{threads} threads");
        }
    }

    #[test]
    fn a_folder_reached_twice_below_the_top_is_entered_once() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("x/dupA")).unwrap();
        fs::create_dir_all(r.join("y/dupB")).unwrap();
        write(&r.join("x/dupA/f"), 100_000);
        write(&r.join("y/dupB/f"), 100_000);
        for threads in [1, 4] {
            let rows = count_with(&r, threads);
            assert!(rows.iter().all(|r| !r.dup), "only the top level is marked");
            let total: u64 = rows.iter().map(|r| r.size).sum();
            let want = own(&r.join("x"))
                + own(&r.join("y"))
                + own(&r.join("x/dupA"))
                + own(&r.join("x/dupA/f"));
            assert_eq!(total, want, "{threads} threads");
        }
    }

    #[test]
    fn rows_sort_by_size_then_name_and_sizes_only_grow() {
        let rows = vec![row("b", 5), row("a", 5), row("c", 9), row("d", 0)];
        assert_eq!(sort_order(&rows), [2, 1, 0, 3]);
        let mut rows = vec![Row {
            done: false,
            ..row("x", 10)
        }];
        let size = |id, size, done| Msg::Size {
            id,
            size,
            errors: 0,
            done,
        };
        apply(&mut rows, &size(0, 4, false));
        assert_eq!(rows[0].size, 10, "an older, smaller report is ignored");
        apply(&mut rows, &size(0, 30, true));
        apply(&mut rows, &size(0, 99, false));
        assert_eq!((rows[0].size, rows[0].done), (30, true), "done stays");
        apply(&mut rows, &size(7, 1, true));
    }

    #[test]
    fn percent_and_bar_are_pure_text() {
        assert_eq!(percent_text(0, 100), "0%");
        assert_eq!(percent_text(5, 0), "0%");
        assert_eq!(percent_text(1, 10_000), "<0.1%");
        assert_eq!(percent_text(123, 1000), "12.3%");
        assert_eq!(percent_text(1000, 1000), "100%");
        assert_eq!(percent_text(1, 3), "33.3%");
        assert_eq!(bar_text(10, 10, 4), "████");
        assert_eq!(bar_text(5, 10, 4), "██░░");
        assert_eq!(bar_text(0, 10, 4), "░░░░");
        assert_eq!(bar_text(1, 1000, 4), "█░░░", "never empty when not zero");
        assert_eq!(bar_text(3, 0, 4), "░░░░");
        assert_eq!(bar_text(7, 10, 0), "");
    }

    #[test]
    fn errors_found_after_a_row_is_done_still_count() {
        let row = |done| Row {
            name: "a".into(),
            kind: Kind::Dir,
            size: 4096,
            errors: 0,
            done,
            other_dev: false,
            dup: false,
        };
        let mut rows = vec![row(true)];
        apply(
            &mut rows,
            &Msg::Size {
                id: 0,
                size: 0,
                errors: 2,
                done: false,
            },
        );
        assert_eq!(rows[0].errors, 2);
        assert_eq!(rows[0].size, 4096, "the size stays");
        assert!(rows[0].done, "a finished row stays so");
    }

    #[test]
    fn a_scan_with_a_stop_calls_it_when_cancelled_or_dropped() {
        use std::sync::atomic::AtomicUsize;
        let calls = Arc::new(AtomicUsize::new(0));
        let (_tx, rx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&calls);
        let scan = Scan::with_stop(rx, Arc::clone(&flag), move || {
            c.fetch_add(1, Relaxed);
        });
        scan.cancel();
        assert!(flag.load(Relaxed));
        assert_eq!(calls.load(Relaxed), 1);
        drop(scan);
        assert_eq!(calls.load(Relaxed), 2, "dropping cancels too");
    }

    /// Real metadata of a folder and of a one-byte file, for listings that
    /// are made up.
    fn samples(t: &tempfile::TempDir) -> (Metadata, Metadata) {
        let r = root_of(t);
        fs::create_dir(r.join("sample-dir")).unwrap();
        write(&r.join("sample-file"), 1);
        (
            fs::symlink_metadata(r.join("sample-dir")).unwrap(),
            fs::symlink_metadata(r.join("sample-file")).unwrap(),
        )
    }

    /// A root holding one folder `big` of `n` files; every 100 files the
    /// listing of `big` waits `pause`.
    fn flat(
        root: &Path,
        (dir_md, file_md): (Metadata, Metadata),
        n: usize,
        pause: Duration,
    ) -> impl Fn(&Path) -> std::io::Result<EntIter> + Sync {
        let root = root.to_path_buf();
        move |dir: &Path| -> std::io::Result<EntIter> {
            if dir == root {
                return Ok(Box::new(std::iter::once(Ok(Ent {
                    name: "big".into(),
                    path: root.join("big"),
                    md: Ok(dir_md.clone()),
                }))));
            }
            let (dir, file_md) = (dir.to_path_buf(), file_md.clone());
            Ok(Box::new((0..n).map(move |i| {
                if i % 100 == 99 {
                    std::thread::sleep(pause);
                }
                Ok(Ent {
                    name: format!("f{i}").into(),
                    path: dir.join(format!("f{i}")),
                    md: Ok(file_md.clone()),
                })
            })))
        }
    }

    #[test]
    fn a_long_folder_reports_its_size_so_far_before_it_ends() {
        let t = tempfile::tempdir().unwrap();
        let both = samples(&t);
        let (own, each) = (entry_size(&both.0), entry_size(&both.1));
        let root = PathBuf::from("/fake-root");
        let list = flat(&root, both, 1000, Duration::from_millis(60));
        let msgs = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let send = |m| msgs.lock().unwrap().push(m);
        run_with(&root, &cancel, 1, &send, &|md, _| dir_key(md), &list);
        let sizes: Vec<(u64, bool)> = msgs
            .into_inner()
            .unwrap()
            .iter()
            .filter_map(|m| match m {
                Msg::Size { size, done, .. } => Some((*size, *done)),
                _ => None,
            })
            .collect();
        let last = sizes.last().copied().unwrap();
        assert_eq!(last, (own + 1000 * each, true));
        assert!(
            sizes
                .iter()
                .any(|&(s, done)| !done && s > own && s < last.0),
            "a size before the end: {sizes:?}"
        );
        assert!(sizes.windows(2).all(|w| w[0].0 <= w[1].0), "only grows");
    }

    #[test]
    fn idle_workers_wait_instead_of_polling() {
        let t = tempfile::tempdir().unwrap();
        let root = PathBuf::from("/fake-root");
        // one folder that takes ~300 ms; three workers have nothing to do
        let list = flat(&root, samples(&t), 300, Duration::from_millis(100));
        let idle = AtomicUsize::new(0);
        let cancel = AtomicBool::new(false);
        walk(
            &root,
            &cancel,
            4,
            &|_| {},
            &|md, _| dir_key(md),
            &list,
            &idle,
        );
        let woke = idle.load(Relaxed);
        assert!(woke < 100, "{woke} wake-ups of idle workers in 300 ms");
    }

    #[test]
    fn an_entry_of_the_folder_that_cannot_be_read_is_reported_as_unreadable() {
        let t = tempfile::tempdir().unwrap();
        let (_, file_md) = samples(&t);
        let root = PathBuf::from("/fake-root");
        let list = move |dir: &Path| -> std::io::Result<EntIter> {
            let ok = Ent {
                name: "ok".into(),
                path: dir.join("ok"),
                md: Ok(file_md.clone()),
            };
            let no_md = Ent {
                name: "nomd".into(),
                path: dir.join("nomd"),
                md: Err(std::io::Error::other("gone")),
            };
            Ok(Box::new(
                vec![Ok(ok), Err(std::io::Error::other("bad")), Ok(no_md)].into_iter(),
            ))
        };
        let msgs = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let send = |m| msgs.lock().unwrap().push(m);
        run_with(&root, &cancel, 1, &send, &|md, _| dir_key(md), &list);
        let msgs = msgs.into_inner().unwrap();
        assert!(msgs.contains(&Msg::Unreadable(1)), "{msgs:?}");
        let Some(Msg::Listed(rows)) = msgs.first() else {
            panic!("listed first: {msgs:?}");
        };
        assert_eq!(rows.len(), 2, "the bad entry has no row");
        assert_eq!(by_name(rows, "nomd").errors, 1, "no metadata: one error");
        assert_eq!(by_name(rows, "ok").errors, 0);
    }

    /// A junction is a folder that is somewhere else: it counts as itself
    /// and is not entered (no admin rights needed to make one).
    #[cfg(windows)]
    #[test]
    fn a_junction_is_not_entered() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("target")).unwrap();
        write(&r.join("target/payload"), 50_000);
        fs::create_dir_all(r.join("sub/deep")).unwrap();
        write(&r.join("sub/deep/own"), 10);
        // mklink wants the plain path, not the `\\?\` one `canonicalize` gives
        let plain = t.path();
        let mklink = |link: PathBuf| {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(plain.join("target"))
                .output()
                .unwrap();
            assert!(status.status.success(), "mklink: {status:?}");
        };
        mklink(plain.join("link"));
        // cmd reads `/deep` as a switch: the path must use backslashes
        mklink(plain.join("sub").join("deep").join("link2"));
        let (rows, end) = count(&r, 2);
        assert!(matches!(end, Msg::End { error: None, .. }));
        assert_eq!(by_name(&rows, "target").size, 50_000);
        assert!(
            by_name(&rows, "link").size < 50_000,
            "the junction's target was counted: {rows:?}"
        );
        assert!(
            by_name(&rows, "sub").size < 50_000,
            "a junction below was entered"
        );
        assert!(by_name(&rows, "link").errors == 0 && by_name(&rows, "link").done);
    }
}
