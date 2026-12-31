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

use crate::coalesce;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{AcqRel, Acquire};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::cloud::{Rules, Skip};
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
    /// The folder itself was left out: not entered, counted as 0.
    pub skip: Option<Skip>,
    /// Cloud folders left out inside it.
    pub cloud: u32,
    /// Folders inside it that are not downloaded, left out too.
    pub away: u32,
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
    /// Folders left out inside a child, so far (only grows).
    Skipped { id: usize, cloud: u32, away: u32 },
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

/// What an entry that is no folder takes. A Windows placeholder that is not
/// downloaded takes what is on disk (nothing when that is not told), not its
/// length.
pub(crate) fn file_size(path: &Path, md: &Metadata) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if crate::cloud::recall_attributes(md.file_attributes()) {
            return crate::cloud::marked_on_disk(md.file_attributes(), || {
                crate::cloud::size_on_disk(path)
            });
        }
    }
    let _ = path;
    entry_size(md)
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

/// The channel a count reports on: a row's newest size takes the place of the
/// one not read yet. What ends a row, the listing and the end are all kept.
pub fn channel() -> (coalesce::Sender<Msg>, coalesce::Receiver<Msg>) {
    coalesce::merging(superseded, newer)
}

fn superseded(msg: &Msg) -> Option<u64> {
    match msg {
        Msg::Size {
            id, done: false, ..
        } => Some(*id as u64 * 2),
        Msg::Skipped { id, .. } => Some(*id as u64 * 2 + 1),
        Msg::Unreadable(_) => Some(u64::MAX),
        _ => None,
    }
}

/// Two counts of one thing, which may be sent out of order: all of them grow.
fn newer(old: Msg, new: Msg) -> Msg {
    match (old, new) {
        (
            Msg::Size {
                size: a,
                errors: ea,
                ..
            },
            Msg::Size {
                id,
                size,
                errors,
                done,
            },
        ) => Msg::Size {
            id,
            size: size.max(a),
            errors: errors.max(ea),
            done,
        },
        (
            Msg::Skipped {
                cloud: c, away: a, ..
            },
            Msg::Skipped { id, cloud, away },
        ) => Msg::Skipped {
            id,
            cloud: cloud.max(c),
            away: away.max(a),
        },
        (Msg::Unreadable(a), Msg::Unreadable(b)) => Msg::Unreadable(a.max(b)),
        (_, new) => new,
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
        Msg::Skipped { id, cloud, away } => {
            if let Some(r) = rows.get_mut(*id) {
                r.cloud = r.cloud.max(*cloud);
                r.away = r.away.max(*away);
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
        // what was left out has no size: not among the small ones
        rows[a]
            .skip
            .is_some()
            .cmp(&rows[b].skip.is_some())
            .then_with(|| rows[b].size.cmp(&rows[a].size))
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

/// What a whole folder holds, kept while a walk goes (the properties box);
/// the disk usage pane keeps none.
#[derive(Debug, Default)]
pub struct Totals {
    /// The lengths of the regular files.
    pub bytes: AtomicU64,
    /// [`entry_size`] of everything, the folder itself included.
    pub disk: AtomicU64,
    /// Entries that are not folders (links too).
    pub files: AtomicU64,
    /// Folders below the one counted.
    pub folders: AtomicU64,
    /// Folders that could not be read, in whole or in part.
    pub unreadable: AtomicU64,
    /// A folder on another file system was not entered.
    pub other_dev: AtomicBool,
    /// Cloud folders left out.
    pub cloud: AtomicU64,
    /// Folders not downloaded, left out.
    pub away: AtomicU64,
}

/// Count all of `root` into `totals`, which can be read while it goes.
pub fn count(
    root: &Path,
    cancel: &AtomicBool,
    threads: usize,
    totals: &Totals,
) -> Result<(), String> {
    count_under(root, cancel, threads, totals, &Rules::real())
}

/// [`count`] with the rules given (tests feed their own).
pub fn count_under(
    root: &Path,
    cancel: &AtomicBool,
    threads: usize,
    totals: &Totals,
    rules: &Rules,
) -> Result<(), String> {
    let failed = Mutex::new(None);
    walk(
        root,
        cancel,
        threads,
        &|m| {
            if let Msg::End { error: Some(e), .. } = m {
                *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
            }
        },
        &|md, _| dir_key(md),
        &read_ents,
        &Watch {
            idle: &AtomicUsize::new(0),
            totals: Some(totals),
            rules,
        },
    );
    match failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl Totals {
    fn skipped(&self, why: Skip) {
        match why {
            Skip::Cloud => &self.cloud,
            Skip::NotDownloaded => &self.away,
        }
        .fetch_add(1, Relaxed);
    }

    /// A folder below the one counted, seen for the first time.
    fn folder(&self, md: &Metadata) {
        self.folders.fetch_add(1, Relaxed);
        self.disk.fetch_add(entry_size(md), Relaxed);
    }

    /// An entry that is no folder; `first`: not counted under another name.
    fn file(&self, md: &Metadata, first: bool) {
        self.files.fetch_add(1, Relaxed);
        if first {
            self.disk.fetch_add(entry_size(md), Relaxed);
            if md.is_file() {
                self.bytes.fetch_add(md.len(), Relaxed);
            }
        }
    }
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
        &Watch {
            idle: &AtomicUsize::new(0),
            totals: None,
            rules: &Rules::real(),
        },
    );
}

/// What a walk reports besides its messages.
struct Watch<'a> {
    /// How often a worker woke with nothing to do (tests look).
    idle: &'a AtomicUsize,
    totals: Option<&'a Totals>,
    /// What is left out of the walk.
    rules: &'a Rules,
}

/// [`run_with`] with something to watch it by.
fn walk(
    root: &Path,
    cancel: &AtomicBool,
    threads: usize,
    send: &(dyn Fn(Msg) + Sync),
    dir_key: &DirKeyFn,
    list: &ListFn,
    watch: &Watch,
) {
    let end = |error: Option<String>| Msg::End {
        cancelled: cancel.load(Relaxed),
        error,
    };
    // listing it would start a download, even when it is the one asked for;
    // on Windows any look at it may, so its path is asked about first
    if watch.rules.away_by_path(root) {
        return send(end(Some(not_counted())));
    }
    let root_md = std::fs::symlink_metadata(root);
    if std::fs::metadata(root).is_ok_and(|md| watch.rules.not_downloaded(root, &md)) {
        return send(end(Some(not_counted())));
    }
    // a cloud folder is left out of a count made from above, not of its own
    // decided on the real paths: a link to a folder is that folder
    let real_root = crate::cloud::resolved(root);
    let real = |path: &Path| {
        path.strip_prefix(root)
            .map_or_else(|_| path.to_path_buf(), |rest| real_root.join(rest))
    };
    let leave_cloud = !watch.rules.inside_cloud(&real_root);
    let skip = |path: &Path, md: &Metadata| {
        if watch.rules.not_downloaded(path, md) {
            Some(Skip::NotDownloaded)
        } else {
            (leave_cloud && watch.rules.is_cloud_below(&real(path), &real_root))
                .then_some(Skip::Cloud)
        }
    };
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
        if let Some(t) = watch.totals {
            t.disk.fetch_add(entry_size(md), Relaxed);
        }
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
            skip: None,
            cloud: 0,
            away: 0,
        };
        match ent.md {
            Err(_) => row.errors = 1,
            Ok(md) => {
                if md.is_dir() {
                    row.kind = Kind::Dir;
                    // a folder seen before (a bind mount, a loop) counts once
                    let new = seen.first(dir_key(&md, &path));
                    row.dup = !new;
                    let enter = new && pwalk::may_enter(&allowed, &|_| dev_of(&md), &path);
                    row.skip = enter.then(|| skip(&path, &md)).flatten();
                    if let Some(why) = row.skip {
                        if let Some(t) = watch.totals {
                            t.skipped(why);
                        }
                    } else {
                        row.size = if new { entry_size(&md) } else { 0 };
                        row.other_dev = new && !enter;
                        if let Some(t) = watch.totals.filter(|_| new) {
                            t.folder(&md);
                            t.other_dev.fetch_or(!enter, Relaxed);
                        }
                        row.done = !enter;
                        if enter {
                            dirs.push((rows.len(), path));
                        }
                    }
                } else {
                    row.kind = if md.file_type().is_symlink() {
                        Kind::Link
                    } else if md.is_file() {
                        Kind::File
                    } else {
                        Kind::Other
                    };
                    let first = first_sight(&md);
                    row.size = if first { file_size(&path, &md) } else { 0 };
                    if let Some(t) = watch.totals {
                        t.file(&md, first);
                    }
                }
            }
        }
        rows.push(row);
    }
    let sizes: Vec<AtomicU64> = rows.iter().map(|r| AtomicU64::new(r.size)).collect();
    let errors: Vec<AtomicU32> = rows.iter().map(|r| AtomicU32::new(r.errors)).collect();
    // folders left out below each child
    let left_out: Vec<(AtomicU32, AtomicU32)> = rows.iter().map(|_| Default::default()).collect();
    let open: Vec<AtomicUsize> = rows
        .iter()
        .map(|r| AtomicUsize::new(usize::from(r.kind == Kind::Dir && !r.done)))
        .collect();
    let outstanding = AtomicUsize::new(dirs.len());
    let stack = Mutex::new(dirs);
    // idle workers wait here for a job (or the end), not poll
    let more = Condvar::new();
    if let Some(t) = watch.totals
        && (root_errors > 0 || rows.iter().any(|r| r.errors > 0))
    {
        t.unreadable.fetch_add(1, Relaxed);
    }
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
            watch.idle.fetch_add(1, Relaxed);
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
            let (mut cloud, mut away) = (0u32, 0u32);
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
                            let enter = pwalk::may_enter(&allowed, &|_| dev_of(&md), &ent.path);
                            if let Some(why) = enter.then(|| skip(&ent.path, &md)).flatten() {
                                match why {
                                    Skip::Cloud => cloud += 1,
                                    Skip::NotDownloaded => away += 1,
                                }
                                if let Some(t) = watch.totals {
                                    t.skipped(why);
                                }
                                continue;
                            }
                            size += entry_size(&md);
                            if let Some(t) = watch.totals {
                                t.folder(&md);
                                t.other_dev.fetch_or(!enter, Relaxed);
                            }
                            if enter {
                                sub.push((id, ent.path));
                            }
                        } else {
                            let first = first_sight(&md);
                            if first {
                                size += file_size(&ent.path, &md);
                            }
                            if let Some(t) = watch.totals {
                                t.file(&md, first);
                            }
                        }
                    }
                }
            }
            if let Some(t) = watch.totals
                && bad > 0
            {
                t.unreadable.fetch_add(1, Relaxed);
            }
            if cloud + away > 0 {
                let (c, a) = &left_out[id];
                let cloud = c.fetch_add(cloud, AcqRel) + cloud;
                let away = a.fetch_add(away, AcqRel) + away;
                send(Msg::Skipped { id, cloud, away });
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
    pub rx: coalesce::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    /// Also called on cancel: a remote run kills its `ssh` child with it.
    stop: Option<Box<dyn Fn() + Send + Sync>>,
    /// Alive as long as the worker thread is (a local run only: a remote
    /// one is killed with its `ssh`).
    live: Weak<()>,
}

impl Scan {
    pub fn spawn(root: PathBuf) -> Self {
        let (tx, rx) = channel();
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
        rx: coalesce::Receiver<Msg>,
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
    pub fn detached(rx: coalesce::Receiver<Msg>) -> Self {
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

/// Why a folder that is not downloaded has no size.
pub fn not_counted() -> String {
    crate::i18n::t(
        "내려받지 않은 폴더라 세지 않음",
        "not downloaded: not counted",
    )
    .into()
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
            skip: None,
            cloud: 0,
            away: 0,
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

    fn totals(root: &Path, threads: usize) -> (Totals, Result<(), String>) {
        let totals = Totals::default();
        let res = super::count(root, &AtomicBool::new(false), threads, &totals);
        (totals, res)
    }

    /// (lengths, disk, files, folders, unreadable)
    fn read(t: &Totals) -> (u64, u64, u64, u64, u64) {
        (
            t.bytes.load(Relaxed),
            t.disk.load(Relaxed),
            t.files.load(Relaxed),
            t.folders.load(Relaxed),
            t.unreadable.load(Relaxed),
        )
    }

    #[test]
    fn the_totals_of_nested_folders_are_lengths_blocks_and_entry_counts() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        write(&r.join("top"), 7);
        fs::create_dir_all(r.join("a/b/c")).unwrap();
        write(&r.join("a/한 글 it's"), 10_000);
        write(&r.join("a/b/two"), 20_000);
        write(&r.join("a/b/c/three"), 30_000);
        fs::create_dir(r.join("empty")).unwrap();
        let disk: u64 = [
            "",
            "top",
            "a",
            "a/한 글 it's",
            "a/b",
            "a/b/two",
            "a/b/c",
            "a/b/c/three",
            "empty",
        ]
        .iter()
        .map(|p| own(&r.join(p)))
        .sum();
        for threads in [1, 4] {
            let (tot, res) = totals(&r, threads);
            assert_eq!(res, Ok(()));
            assert_eq!(read(&tot), (60_007, disk, 4, 4, 0), "{threads} threads");
            assert!(!tot.other_dev.load(Relaxed));
        }
    }

    #[test]
    fn an_empty_folder_holds_nothing_but_itself() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        let (tot, res) = totals(&r, 4);
        assert_eq!(res, Ok(()));
        assert_eq!(read(&tot), (0, own(&r), 0, 0, 0));
    }

    #[test]
    fn a_missing_folder_is_an_error_of_the_count() {
        let t = tempfile::tempdir().unwrap();
        let (_, res) = totals(&root_of(&t).join("missing"), 2);
        assert!(res.is_err(), "{res:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_totals_take_a_hardlinked_file_once_and_its_two_names_twice() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir(r.join("a")).unwrap();
        write(&r.join("a/x"), 200_000);
        fs::hard_link(r.join("a/x"), r.join("y")).unwrap();
        for threads in [1, 4] {
            let (tot, _) = totals(&r, threads);
            let disk = own(&r) + own(&r.join("a")) + own(&r.join("y"));
            assert_eq!(read(&tot), (200_000, disk, 2, 1, 0), "{threads} threads");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_totals_do_not_follow_a_link_to_a_folder() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("out")).unwrap();
        write(&r.join("out/payload"), 50_000);
        fs::create_dir(r.join("in")).unwrap();
        std::os::unix::fs::symlink(r.join("out"), r.join("in/link")).unwrap();
        let (tot, _) = totals(&r.join("in"), 4);
        let disk = own(&r.join("in")) + own(&r.join("in/link"));
        assert_eq!(read(&tot), (0, disk, 1, 0, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_is_counted_and_told() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: no arguments, cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        write(&r.join("seen"), 10);
        fs::create_dir(r.join("shut")).unwrap();
        write(&r.join("shut/hidden"), 1000);
        fs::set_permissions(r.join("shut"), fs::Permissions::from_mode(0o000)).unwrap();
        let (tot, res) = totals(&r, 4);
        fs::set_permissions(r.join("shut"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(res, Ok(()));
        let (bytes, _, files, folders, unreadable) = read(&tot);
        assert_eq!((bytes, files, folders, unreadable), (10, 1, 1, 1));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_on_another_file_system_is_counted_not_entered_and_told() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        // /dev is a file system of its own wherever these tests run
        let dev = fs::symlink_metadata("/dev").unwrap();
        let other = r.join("mounted");
        let at = r.clone();
        let list = move |dir: &Path| -> std::io::Result<EntIter> {
            assert_eq!(dir, at, "the other file system was entered");
            Ok(Box::new(
                vec![Ok(Ent {
                    name: "mounted".into(),
                    path: other.clone(),
                    md: Ok(dev.clone()),
                })]
                .into_iter(),
            ))
        };
        let tot = Totals::default();
        let idle = AtomicUsize::new(0);
        walk(
            &r,
            &AtomicBool::new(false),
            2,
            &|_| {},
            &|md, _| dir_key(md),
            &list,
            &Watch {
                idle: &idle,
                totals: Some(&tot),
                rules: &Rules::none(),
            },
        );
        assert!(tot.other_dev.load(Relaxed));
        assert_eq!(read(&tot).3, 1);
    }

    #[test]
    fn a_cancelled_count_stops_without_walking_on() {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        for i in 0..50 {
            write(&r.join(format!("f{i}")), 1);
        }
        let tot = Totals::default();
        let res = super::count(&r, &AtomicBool::new(true), 4, &tot);
        assert_eq!(res, Ok(()));
        assert_eq!(tot.files.load(Relaxed), 0);
    }

    /// Rules that call a folder of one of these names cloud, or not
    /// downloaded.
    fn named(cloud: &'static [&str], away: &'static [&str]) -> Rules {
        let is =
            |p: &Path, names: &[&str]| p.file_name().is_some_and(|f| names.iter().any(|n| f == *n));
        Rules::new(
            crate::cloud::Os::Windows,
            None,
            Arc::new(move |p| crate::cloud::Marks {
                onedrive_env: is(p, cloud),
                ..Default::default()
            }),
            Arc::new(move |p, _| is(p, away)),
        )
    }

    /// The pane's run with `rules`; listing `never` is a failure.
    fn count_ruled(root: &Path, rules: &Rules, never: &[&str]) -> (Vec<Row>, Msg) {
        let rows = Mutex::new(Vec::new());
        let end = Mutex::new(None);
        // a panic inside a listing would leave the other workers waiting
        let listed = Mutex::new(Vec::new());
        let list = |dir: &Path| {
            if never.iter().any(|n| dir.ends_with(n)) {
                listed.lock().unwrap().push(dir.to_path_buf());
            }
            read_ents(dir)
        };
        walk(
            root,
            &AtomicBool::new(false),
            4,
            &|m| {
                if matches!(m, Msg::End { .. }) {
                    *end.lock().unwrap() = Some(m);
                } else {
                    apply(&mut rows.lock().unwrap(), &m);
                }
            },
            &|md, _| dir_key(md),
            &list,
            &Watch {
                idle: &AtomicUsize::new(0),
                totals: None,
                rules,
            },
        );
        let listed = listed.into_inner().unwrap();
        assert!(listed.is_empty(), "listed {listed:?}");
        (
            rows.into_inner().unwrap(),
            end.into_inner().unwrap().expect("an End message"),
        )
    }

    /// `drive/` and `deep/a/drive/`, `deep/b/drive/`, `deep/away/`, each
    /// with a file, and `deep/kept`.
    fn clouds() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        for d in ["drive/sub", "deep/a/drive", "deep/b/drive", "deep/away"] {
            fs::create_dir_all(r.join(d)).unwrap();
            write(&r.join(d).join("f"), 100_000);
        }
        write(&r.join("deep/kept"), 5_000);
        (t, r)
    }

    /// A home with a cloud folder where a Mac keeps them.
    #[cfg(unix)]
    fn mac_home() -> (tempfile::TempDir, PathBuf, Rules) {
        let t = tempfile::tempdir().unwrap();
        let r = root_of(&t);
        fs::create_dir_all(r.join("home/Library/CloudStorage/OneDrive/in")).unwrap();
        write(&r.join("home/Library/CloudStorage/OneDrive/in/f"), 100_000);
        write(&r.join("home/kept"), 10);
        let rules = mac_rules(r.join("home"));
        (t, r, rules)
    }

    #[cfg(unix)]
    fn mac_rules(home: PathBuf) -> Rules {
        Rules::new(
            crate::cloud::Os::Mac,
            Some(home),
            Arc::new(|_| Default::default()),
            Arc::new(|_, _| false),
        )
    }

    /// `target` through a link to it, spelled without and with a slash.
    #[cfg(unix)]
    fn through_link(at: &Path, target: &Path) -> [PathBuf; 2] {
        std::os::unix::fs::symlink(target, at).unwrap();
        let mut slashed = at.as_os_str().to_os_string();
        slashed.push("/");
        [at.to_path_buf(), PathBuf::from(slashed)]
    }

    #[cfg(unix)]
    #[test]
    fn a_cloud_folder_is_known_however_the_folder_counted_is_spelled() {
        let (_t, r, rules) = mac_home();
        for root in through_link(&r.join("lnk"), &r.join("home")) {
            let (rows, _) = count_ruled(&root, &rules, &["OneDrive", "in"]);
            assert_eq!(by_name(&rows, "Library").cloud, 1, "{root:?}");
            let tot = Totals::default();
            count_under(&root, &AtomicBool::new(false), 2, &tot, &rules).unwrap();
            assert_eq!(tot.cloud.load(Relaxed), 1, "{root:?}");
        }
        let storage = r.join("home/Library/CloudStorage");
        for root in through_link(&r.join("storage"), &storage) {
            let (rows, _) = count_ruled(&root, &rules, &["OneDrive", "in"]);
            assert_eq!(
                by_name(&rows, "OneDrive").skip,
                Some(Skip::Cloud),
                "{root:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_cloud_folder_is_inside_it() {
        let (_t, r, rules) = mac_home();
        let drive = r.join("home/Library/CloudStorage/OneDrive");
        for root in through_link(&r.join("drive"), &drive) {
            let (rows, _) = count_ruled(&root, &rules, &[]);
            let inside = by_name(&rows, "in");
            assert_eq!((inside.skip, inside.cloud), (None, 0), "{root:?}");
            assert!(inside.size >= 100_000, "{root:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_left_out_of_a_cloud_folder_counted_through_a_link() {
        let (_t, r) = clouds();
        fs::create_dir(r.join("drive/other")).unwrap();
        write(&r.join("drive/other/f"), 10);
        // cloud by their own names, as marked folders are
        let rules = named(&["drive", "other"], &[]);
        for root in through_link(&r.join("lnk"), &r.join("drive")) {
            let (rows, _) = count_ruled(&root, &rules, &[]);
            assert_eq!(by_name(&rows, "other").skip, None, "{root:?}");
        }
    }

    /// What is counted is the target: where the link to it lives does not
    /// make it a cloud folder's own.
    #[cfg(unix)]
    #[test]
    fn a_link_in_a_cloud_folder_that_points_outside_is_counted_as_outside() {
        let (_t, r) = clouds();
        let rules = named(&["drive"], &[]);
        for root in through_link(&r.join("drive/밖 it's"), &r.join("deep")) {
            let (rows, _) = count_ruled(&root, &rules, &[]);
            assert_eq!(by_name(&rows, "a").cloud, 1, "{root:?}");
            let tot = Totals::default();
            count_under(&root, &AtomicBool::new(false), 2, &tot, &rules).unwrap();
            assert_eq!(tot.cloud.load(Relaxed), 2, "{root:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_home_that_is_a_link_is_resolved_too() {
        let (_t, r, _) = mac_home();
        through_link(&r.join("me"), &r.join("home"));
        let rules = mac_rules(r.join("me"));
        let (rows, _) = count_ruled(&r.join("home"), &rules, &["OneDrive", "in"]);
        assert_eq!(by_name(&rows, "Library").cloud, 1);
    }

    #[test]
    fn a_cloud_folder_has_its_row_but_is_not_read_and_counts_nothing() {
        let (_t, r) = clouds();
        let never = ["drive", "drive/sub", "away"];
        let (rows, _) = count_ruled(&r, &named(&["drive"], &["away"]), &never);
        let d = by_name(&rows, "drive");
        assert_eq!((d.kind, d.size, d.done), (Kind::Dir, 0, true));
        assert_eq!((d.skip, d.cloud, d.away), (Some(Skip::Cloud), 0, 0));
        let deep = by_name(&rows, "deep");
        assert_eq!((deep.skip, deep.cloud, deep.away), (None, 2, 1));
        let want = own(&r.join("deep"))
            + own(&r.join("deep/a"))
            + own(&r.join("deep/b"))
            + own(&r.join("deep/kept"));
        assert_eq!(deep.size, want);
    }

    #[test]
    fn inside_a_cloud_folder_everything_downloaded_is_counted() {
        let (_t, r) = clouds();
        fs::create_dir(r.join("drive/away")).unwrap();
        fs::create_dir(r.join("drive/sub/drive")).unwrap();
        write(&r.join("drive/sub/drive/f"), 10);
        let rules = named(&["drive"], &["away"]);
        for root in [r.join("drive"), r.join("drive/sub")] {
            let (rows, _) = count_ruled(&root, &rules, &["away"]);
            assert!(rows.iter().all(|x| x.cloud == 0), "{rows:?}");
            assert!(rows.iter().all(|x| x.skip != Some(Skip::Cloud)));
        }
        let (rows, _) = count_ruled(&r.join("drive"), &rules, &["away"]);
        assert_eq!(by_name(&rows, "away").skip, Some(Skip::NotDownloaded));
        assert!(by_name(&rows, "sub").size > 100_000);
    }

    #[test]
    fn a_folder_that_is_not_downloaded_is_not_listed_even_by_itself() {
        let (_t, r) = clouds();
        let rules = named(&[], &["away"]);
        let (rows, end) = count_ruled(&r.join("deep/away"), &rules, &["away"]);
        assert!(rows.is_empty());
        assert!(matches!(end, Msg::End { error: Some(_), .. }), "{end:?}");
        let tot = Totals::default();
        let res = count_under(
            &r.join("deep/away"),
            &AtomicBool::new(false),
            2,
            &tot,
            &rules,
        );
        assert!(res.is_err());
    }

    #[test]
    fn the_totals_leave_cloud_folders_out_and_say_how_many() {
        let (_t, r) = clouds();
        let tot = Totals::default();
        let rules = named(&["drive"], &["away"]);
        count_under(&r, &AtomicBool::new(false), 4, &tot, &rules).unwrap();
        assert_eq!(tot.cloud.load(Relaxed), 3);
        assert_eq!(tot.away.load(Relaxed), 1);
        // deep, deep/a, deep/b; only deep/kept
        assert_eq!(read(&tot).0, 5_000);
        assert_eq!(read(&tot).2, 1);
        assert_eq!(read(&tot).3, 3);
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
                Msg::Size { .. } | Msg::Unreadable(_) | Msg::Skipped { .. } => {}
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
            skip: None,
            cloud: 0,
            away: 0,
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
        let (_tx, rx) = channel();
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
            &Watch {
                idle: &idle,
                totals: None,
                rules: &Rules::none(),
            },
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

    #[test]
    fn a_folder_marked_by_its_path_is_asked_about_before_anything_else() {
        let (_t, r) = clouds();
        let root = r.join("deep/away");
        let marked = root.clone();
        // the metadata says nothing: only the listing would tell
        let rules = named(&[], &[]).with_away_path(Arc::new(move |p| p == marked));
        let (rows, end) = count_ruled(&root, &rules, &["away"]);
        assert!(rows.is_empty());
        assert!(matches!(end, Msg::End { error: Some(_), .. }), "{end:?}");
    }

    #[test]
    fn sizes_nobody_reads_are_kept_as_the_newest_of_each_row() {
        let (tx, rx) = channel();
        let size = |id, size, done| Msg::Size {
            id,
            size,
            errors: 0,
            done,
        };
        for n in 1..=10_000 {
            tx.send(size(0, n, false)).unwrap();
            tx.send(size(1, n, false)).unwrap();
            tx.send(Msg::Unreadable(n as u32)).unwrap();
        }
        // sent late by another thread: the count does not go back
        tx.send(size(1, 5, false)).unwrap();
        tx.send(Msg::Unreadable(5)).unwrap();
        tx.send(size(0, 10_001, true)).unwrap();
        tx.send(Msg::End {
            cancelled: false,
            error: None,
        })
        .unwrap();
        let got: Vec<Msg> = rx.try_iter().collect();
        eprintln!("HDIR-356 size messages waiting after 30,000: {}", got.len());
        assert_eq!(got.len(), 5, "messages wait");
        assert!(got.contains(&Msg::Unreadable(10_000)));
        assert!(got.contains(&size(0, 10_001, true)));
        assert!(got.contains(&size(1, 10_000, false)));
        assert!(matches!(got.last(), Some(Msg::End { .. })));
    }
}
